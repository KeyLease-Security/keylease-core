#![no_std]
// Documentation coverage (CONTRIBUTING.md#text-and-documentation-checks).
// `missing_docs` cannot simply be on: the Soroban `#[contract*]` macros emit
// public items (`spec_xdr`, event `publish`, the client's `new`/`env`/`address`)
// that carry no docs and cannot be given any, and a lint level cannot be scoped
// to one macro expansion. scripts/check-missing-docs.sh builds with this cfg and
// fails on every finding outside those expansions; the Rustdoc job runs it.
#![cfg_attr(keylease_doc_lint, warn(missing_docs))]
// No unsafe code in contract crates (CONTRIBUTING.md#unsafe-code-and-std).
// `forbid` on the deployed Wasm. On the host, soroban-sdk's `testutils`
// feature registers contracts through `ctor`, whose expansion carries its own
// `#[allow(unsafe_code)]`, which `forbid` rejects; `deny` still rejects any
// unsafe written in this crate. scripts/check-no-std.sh checks these lines.
#![cfg_attr(target_family = "wasm", forbid(unsafe_code))]
#![cfg_attr(not(target_family = "wasm"), deny(unsafe_code))]

//! # KeyLease Registry
//!
//! KeyLease lets API and RPC providers sell **time-bound, ephemeral micro-leases**
//! instead of long-lived static credentials. A consumer locks a micropayment in
//! Soroban escrow and receives an on-chain authorization that the provider can
//! verify cheaply, while the consumer is protected by an automatic refund path.
//!
//! ## Lifecycle
//!
//! ```text
//!  provider                     registry                        consumer
//!     |                            |                                |
//!     |-- register_service(rate) ->|                                |
//!     |                            |<-- create_lease(calls, secs) --|
//!     |                            |    (escrow = rate * calls)     |
//!     |                            |                                |
//!     |-- settle_lease(used) ----->|  propose payout + refund       |
//!     |                            |  (24h challenge window opens)  |
//!                                  |<-- challenge_settlement ------ |
//!                                  |-- resolve_challenge (admin) -->|
//!     |                            |  finalize after window         |
//!                                  |<-- request_early_cancel ------- |
//!     |-- approve/reject --------->|  consent releases unused funds |
//!     |                            |                                |
//!                                  |  (if provider never settles)   |
//!                                  |<-- revoke_expired_lease ------ |
//!                                  |  (full refund after 24h)       |
//! ```
//!
//! ## Trust model
//!
//! * The provider is trusted only to report *how many* calls were consumed, and
//!   only for leases it owns. It can never withdraw more than
//!   `allocated_calls * rate_per_call`, and it can only settle once.
//! * A consumer can always reclaim the full deposit if the provider fails to
//!   settle within [`SETTLE_GRACE_PERIOD_SECS`] of expiry. A reclaimed lease
//!   ends as `LeaseStatus::Revoked`, so a refund is never mistaken for revenue.
//! * A settlement does not pay out immediately: the consumer has
//!   [`CHALLENGE_WINDOW_SECS`] to dispute the reported call count, and the
//!   admin resolves a raised challenge.
//! * A published price is bounded by [`MAX_RATE_PER_CALL`], which equals the
//!   per-lease deposit cap, so the deposit a consumer is quoted can always be
//!   computed and the cheapest lease of any listed service can always be funded.
//! * A lease can be funded by a delegate, but only with the consumer's own
//!   signature, and the deposit and the refund stay on the consumer.
//! * All ledger math uses checked arithmetic; overflow reverts the transaction.
//!
//! ## Stellar / Soroban dependencies
//!
//! This contract is not a generic escrow with a Stellar logo on it; it is built
//! out of Soroban primitives:
//!
//! * **SEP-41 tokens** — every deposit and payout is a cross-contract call to a
//!   Stellar Asset Contract or a custom SEP-41 token.
//! * **`Address` auth** — every actor is a Stellar account (`G...`) or contract
//!   (`C...`) address authenticated by the host's `require_auth()`.
//! * **Contract events** — every transition emits a typed Soroban event (see
//!   [`LeaseCreated`]) so indexers can follow escrow without polling. Every payload
//!   carries a `schema_version` key so a stream that spans an upgrade stays
//!   decodable.
//! * **Ledger time** — expiry is measured in ledger timestamps, not wall clocks.
//! * **Persistent storage TTL** — a lease entry is extended for its full
//!   duration plus the grace period whenever it is written, so escrow cannot
//!   fall off the ledger. Reads never extend: `bump_lease` and `bump_service`
//!   keep an entry alive on their own terms (see `storage`).
//! * **Two-step admin rotation** — the admin role moves only when the current
//!   admin proposes a successor and that successor authorizes acceptance, so a
//!   typo or an unreachable address can never strand upgrade and token control.
//! * **Wasm upgrades** — the admin proposes a new Wasm through the Soroban
//!   deployer and may only execute it after a 24-hour on-ledger delay, giving
//!   consumers time to exit; `contractmeta!` identifies the running version.
//!   The storage schema is versioned: state-changing calls stop until the
//!   admin runs `migrate` after an upgrade, and a downgrade is rejected.

mod errors;
mod events;
mod storage;
mod types;

#[cfg(test)]
mod test;

#[cfg(test)]
mod test_abi;

#[cfg(test)]
mod test_ed25519;

#[cfg(test)]
mod test_wasm;

use soroban_sdk::{
    contract, contractimpl, token, xdr::ToXdr, Address, Bytes, BytesN, Env, String, Vec,
};

pub use crate::errors::Error;
pub use crate::events::{
    AdminTransferAccepted, AdminTransferCanceled, AdminTransferProposed, ContractUpgraded,
    EmergencyPaused, EmergencyUnpaused, EscrowCapSet, EscrowTokenSet, LeaseCancellationRejected,
    LeaseCancellationRequested, LeaseCancellationWithdrawn, LeaseCancelled,
    LeaseChallengeCancelled, LeaseChallengeResolved, LeaseChallenged, LeaseCreated, LeaseDelegated,
    LeaseRevoked, LeaseSettled, LeaseSettlementProposed, LeaseTransferAccepted,
    LeaseTransferCanceled, LeaseTransferProposed, LeaseTransferred, ProtocolFeeCanceled,
    ProtocolFeeExecuted, ProtocolFeeProposed, ProtocolFeeSet, RegistryInitialized, SchemaMigrated,
    ServiceAttestorSet, ServiceAttestorsSet, ServiceEndpointUpdated, ServiceLimitsSet,
    ServiceOpenLeaseLimitSet, ServiceRateChanged, ServiceRateUpdated, ServiceRegistered,
    ServiceRetired, ServiceStatusChanged, UpgradeCancelled, UpgradeProposed, UsageDelegateChanged,
    EVENT_SCHEMA_VERSION,
};
pub use crate::storage::SCHEMA_VERSION;
pub use crate::types::{
    AttestorSet, AttestorSignature, BundleSettlement, CancelRequest, ChallengePage, Lease,
    LeaseBundle, LeasePage, LeaseQuote, LeaseStatus, PartialSettlement, PendingAdminTransfer,
    PendingUpgrade, ProviderServicePage, ProviderStats, Service, ServicePage, ServiceStats,
    Settlement, SettlementFee, SettlementPage, SettlementState, ThresholdUsageAttestation,
    UsageAttestation,
};

// On-chain contract metadata, readable from the ledger without the source.
soroban_sdk::contractmeta!(key = "name", val = "KeyLeaseRegistry");
soroban_sdk::contractmeta!(key = "version", val = env!("CARGO_PKG_VERSION"));
// The event payload schema is versioned independently of the release: `version`
// moves on every deploy, this only when an event gains or loses a field.
soroban_sdk::contractmeta!(key = "eventSchemaVersion", val = "2");
// The storage schema this Wasm reads and writes (`storage::SCHEMA_VERSION`),
// readable before the Wasm is installed, so a reviewer can tell from the
// uploaded artifact whether an upgrade will need `migrate`.
soroban_sdk::contractmeta!(key = "storageSchemaVersion", val = "2");
soroban_sdk::contractmeta!(
    key = "description",
    val = "Time-bound micro-leases for API/RPC access, escrowed with SEP-41 tokens on Stellar."
);
soroban_sdk::contractmeta!(
    key = "repository",
    val = "https://github.com/KeyLease-Security/keylease-core"
);

/// Grace period after lease expiry during which the provider may still settle.
/// After this window elapses, the consumer may reclaim the full deposit.
pub const SETTLE_GRACE_PERIOD_SECS: u64 = 24 * 60 * 60;

/// How long an early-cancellation request remains valid after it is filed.
pub const CANCEL_REQUEST_VALIDITY_SECS: u64 = 7 * 24 * 60 * 60;

/// Mandatory wait between proposing and executing a Wasm upgrade.
///
/// The delay is the consumers' exit window: a proposal is public for 24 hours
/// on-ledger before any new rules can take effect, so a lease created under the
/// current code can be settled before the contract changes underneath it.
pub const UPGRADE_DELAY_SECS: u64 = 24 * 60 * 60;

/// Mandatory wait between proposing and executing a protocol fee change.
pub const FEE_CHANGE_DELAY_SECS: u64 = 24 * 60 * 60;

/// Window after a settlement is proposed during which the consumer may dispute
/// the provider's reported call count. The payout stays locked until it closes.
pub const CHALLENGE_WINDOW_SECS: u64 = 24 * 60 * 60;

/// Longest lease the TTL policy is guaranteed to keep alive.
///
/// Persistent entries are extended to cover the full lease term, the 24-hour
/// grace window and a one-day read buffer, so this bound guarantees a lease can
/// never outlive its storage entry: the largest extension it asks for is
/// 552,960 ledgers, against `storage::MAX_ENTRY_TTL_LEDGERS` (1,555,200) and
/// the network's own `maxEntryTtl` (6,312,000 ledgers on Pubnet and Testnet).
pub const MAX_LEASE_DURATION_SECS: u64 = 30 * 24 * 60 * 60;

/// Denominator for protocol fee rates expressed in basis points.
pub const BASIS_POINTS_DENOMINATOR: u32 = 10_000;

/// Maximum protocol fee: 1,000 basis points (10%).
pub const MAX_PROTOCOL_FEE_BPS: u32 = 1_000;

/// Largest deposit a single lease may escrow, in the escrow token's base unit.
///
/// `required_deposit` is `rate_per_call * requested_calls`, so one extra zero in
/// either input is multiplied straight into an escrow transfer. Checked
/// arithmetic only rejects a product that does not fit `i128`; it cannot tell a
/// deliberate wholesale lease from a fat-fingered one. This bound is the second
/// guard, and it is what stops a token-scale change — a deployment pointed at a
/// token with more decimals than the native asset — from turning a small lease
/// into a large one.
///
/// One trillion base units is 100,000 of a seven-decimal token — XLM in every
/// documented deployment — which is 2,000 times the largest amount in the
/// worked protocol examples (500,000,000 base units). No documented lease shape
/// reaches it, so the bound is invisible in normal use. Because it is denominated
/// in base units and not in whole tokens, a deployment that switches to a token
/// with more decimals gets a tighter ceiling in real terms, which is the
/// direction the guard should fail in.
///
/// It is a compile-time constant rather than admin storage on purpose: the guard
/// protects consumers from the contract's own arithmetic, so raising it should
/// cost a Wasm upgrade and a release note, not one unsigned transaction.
pub const MAX_LEASE_DEPOSIT: i128 = 1_000_000_000_000;

/// Highest per-call price a provider may publish, in the escrow token's
/// smallest unit. It is deliberately set to [`MAX_LEASE_DEPOSIT`].
///
/// Two properties follow from that equality and both are test-pinned:
///
/// 1. **No listing can price itself out of the market.** The cheapest lease of
///    a service costs one call at `rate_per_call`, so a rate at or below the
///    deposit cap is always fundable, and a rate above it describes a service
///    nobody could ever rent. Reverting at registration is honest feedback
///    rather than a lease-time failure.
/// 2. **Deposit arithmetic stops being a surprise.** Before this bound the only
///    ceiling on a rate was `checked_mul` failing deep inside `create_lease`
///    with `Overflow`, which a consumer cannot predict from a listing. With the
///    bound, the worst legal product is `MAX_LEASE_DEPOSIT * u32::MAX`, about
///    4.3e21 and below 2^72 — inside `i128` (2^127) by roughly 10^17.
///
/// `create_lease` and `settle_lease` keep their own `checked_mul` guards: those
/// cover the deposit cap and the paths this constant does not bound, not
/// pricing.
pub const MAX_RATE_PER_CALL: i128 = MAX_LEASE_DEPOSIT;

/// Largest page [`KeyLeaseRegistry::services_for_provider`], [`KeyLeaseRegistry::get_services`]
/// and [`KeyLeaseRegistry::get_leases`] will serve in one call.
///
/// Every entry on a page costs one ledger read, so an unbounded `limit` would let
/// a single call read a provider's whole index or catalogue and blow the transaction budget.
///
/// Asking for more is rejected with [`Error::InvalidLimit`] rather than
/// silently clamped, so a caller cannot mistake a truncated page for the whole
/// answer.
pub const MAX_PAGE_SIZE: u32 = 100;

/// Cap the ledger footprint of one atomic consumer refund.
pub const MAX_REVOKE_BATCH: u32 = 12;

/// Cap the ledger footprint of one permissionless service TTL bump batch.
pub const MAX_BUMP_BATCH: u32 = 20;

/// Cap the ledger footprint of one atomic batch settlement finalization.
/// Each lease can cost up to three token transfers (payout, protocol fee,
/// refund) plus its settlement and service-stats writes, so the bound is
/// tighter than the TTL-bump batch.
pub const MAX_FINALIZE_BATCH: u32 = 5;

/// Maximum number of seconds an attestation's `valid_until` may be ahead of
/// ledger time. Attestations committing to a validity further into the future
/// are rejected with [`Error::AttestationValidityTooLong`], so a leaked attestor
/// key cannot sign a usage attestation that stays usable indefinitely.
pub const MAX_ATTESTATION_VALIDITY_SECS: u64 = 7 * 24 * 60 * 60;

/// Maximum number of Ed25519 public keys permitted in a threshold
/// [`AttestorSet`], bounding on-chain validation and signature verification.
pub const MAX_ATTESTOR_SET_SIZE: u32 = 16;

/// Domain separator prefixed to every usage-attestation message.
///
/// It keeps a signature produced for this protocol from being valid for some
/// other contract or purpose that happens to sign the same integers, and it is
/// versioned so the message layout can change without old signatures becoming
/// ambiguous.
///
/// `v2` added the 32-byte registry contract id right after the domain, so a
/// signature produced for one deployment is rejected by every other deployment
/// that shares the attestor key. `v1` signatures are no longer accepted.
pub const ATTESTATION_DOMAIN: &[u8] = b"keylease/usage-attestation/v2";

/// Byte length of [`usage_attestation_message`]: the domain separator followed
/// by the registry contract id (32 bytes), `lease_id` (u64), `service_id`
/// (u64), `verified_calls` (u32) and `valid_until` (u64), each big-endian.
pub const ATTESTATION_MESSAGE_LEN: usize = ATTESTATION_DOMAIN.len() + 32 + 8 + 8 + 4 + 8;

/// The exact bytes an attestor signs for a settlement.
///
/// Fixed-width big-endian integers make the encoding canonical: there is one
/// byte string for one set of values, so a signature cannot be replayed against
/// a different interpretation of the same numbers. Every field is bound into the
/// signature, which is what makes a mismatched or stale payload detectable
/// on-chain instead of being a matter of trusting the caller.
///
/// `contract` is the registry the attestation is for; the contract verifies
/// against `env.current_contract_address()`. Its 32-byte contract id (the
/// payload of its `C...` strkey) is bound into the message so a signature for
/// one deployment cannot be replayed against another.
///
/// The attestor signs these bytes directly using Ed25519. Soroban's
/// `Crypto::ed25519_verify` verifies the supplied message as-is, so callers
/// must not pre-hash it. Exposed so an attestor service and its callers build
/// the message with the same code the contract verifies against.
pub fn usage_attestation_message(
    env: &Env,
    contract: &Address,
    lease_id: u64,
    service_id: u64,
    verified_calls: u32,
    valid_until: u64,
) -> Bytes {
    let mut buf = [0u8; ATTESTATION_MESSAGE_LEN];
    let mut at = ATTESTATION_DOMAIN.len();
    buf[..at].copy_from_slice(ATTESTATION_DOMAIN);
    buf[at..at + 32].copy_from_slice(&contract_id_bytes(env, contract));
    at += 32;
    buf[at..at + 8].copy_from_slice(&lease_id.to_be_bytes());
    at += 8;
    buf[at..at + 8].copy_from_slice(&service_id.to_be_bytes());
    at += 8;
    buf[at..at + 4].copy_from_slice(&verified_calls.to_be_bytes());
    at += 4;
    buf[at..at + 8].copy_from_slice(&valid_until.to_be_bytes());

    Bytes::from_slice(env, &buf)
}

/// The raw 32-byte id behind `address`: the contract hash of a `C...`
/// address (the payload its strkey encodes).
///
/// Every Soroban address encodes as an XDR `ScVal::Address` whose last 32
/// bytes are that id, so this avoids the SDK's hazmat address API.
fn contract_id_bytes(env: &Env, address: &Address) -> [u8; 32] {
    let xdr = address.clone().to_xdr(env);
    let len = xdr.len();
    let mut id = [0u8; 32];
    xdr.slice(len - 32..len).copy_into_slice(&mut id);
    id
}

/// How long a proposed admin transfer stays acceptable.
///
/// Long enough for a multisig successor to collect signatures across time zones,
/// short enough that a forgotten proposal does not sit around as a latent
/// hand-over to an address whose key may since have leaked. After the window the
/// proposal can only be cancelled or replaced, never accepted.
pub const ADMIN_TRANSFER_WINDOW_SECS: u64 = 7 * 24 * 60 * 60;

/// How long a proposed lease transfer stays acceptable.
///
/// Mirrors the admin hand-over window: long enough for a recipient to accept
/// across time zones, short enough that a forgotten proposal to an address
/// whose key may since have leaked cannot be accepted later. After the window
/// the proposal can only be cancelled or replaced, never accepted. The lease
/// remains owned and usable by the current consumer until acceptance.
pub const LEASE_TRANSFER_WINDOW_SECS: u64 = 7 * 24 * 60 * 60;

/// The KeyLease registry contract: services, escrowed leases and settlement.
#[contract]
pub struct KeyLeaseRegistry;

#[contractimpl]
impl KeyLeaseRegistry {
    // -----------------------------------------------------------------------
    // Administration
    // -----------------------------------------------------------------------

    /// Initialize the registry and appoint `admin`.
    ///
    /// Can only be called once. The admin is the only account allowed to
    /// configure the escrow token via [`KeyLeaseRegistry::set_token`] or manage upgrades via
    /// [`KeyLeaseRegistry::propose_upgrade`], [`KeyLeaseRegistry::execute_upgrade`] and
    /// [`KeyLeaseRegistry::cancel_upgrade`].
    /// The role can later be handed over with [`KeyLeaseRegistry::propose_admin`]
    /// and [`KeyLeaseRegistry::accept_admin`].
    pub fn init(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        // A stamped schema without an admin can only come from foreign or
        // corrupted state; refuse it rather than adopt data we did not write.
        if storage::is_initialized(&env) || storage::has_schema_version(&env) {
            return Err(Error::AlreadyInitialized);
        }
        storage::set_admin(&env, &admin);
        storage::set_schema_version(&env, SCHEMA_VERSION);
        storage::extend_instance_ttl(&env);
        RegistryInitialized {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
        }
        .publish(&env);
        Ok(())
    }

    /// Trigger an emergency pause. Admin only.
    ///
    /// Blocks new service registrations and lease creations (including the
    /// delegated `create_lease_for` path). It deliberately does **not** block
    /// [`KeyLeaseRegistry::settle_lease`] or
    /// [`KeyLeaseRegistry::revoke_expired_lease`]: escrowed funds must stay
    /// releasable during an incident.
    ///
    /// Idempotent: calling `pause` on an already-paused registry returns
    /// `Ok(())` without writing storage or emitting a second event.
    pub fn pause(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        if storage::is_paused(&env) {
            return Ok(());
        }
        storage::set_paused(&env, true);
        storage::extend_instance_ttl(&env);
        EmergencyPaused {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
        }
        .publish(&env);
        Ok(())
    }

    /// Resume normal operations after an emergency pause. Admin only.
    ///
    /// Idempotent: calling `unpause` on an unpaused registry returns `Ok(())`
    /// without writing storage or emitting a second event.
    pub fn unpause(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        if !storage::is_paused(&env) {
            return Ok(());
        }
        storage::set_paused(&env, false);
        storage::extend_instance_ttl(&env);
        EmergencyUnpaused {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
        }
        .publish(&env);
        Ok(())
    }

    /// Configure the SEP-41 token used to escrow deposits. Admin only.
    ///
    /// Kept as a separate, admin-gated entry point so that deployments can point
    /// the registry at the native Stellar asset contract (SAC) or a custom SEP-41
    /// token without redeploying the registry logic.
    ///
    /// The registry's own address is rejected with `InvalidToken` before any
    /// storage write, so a lease transfer against the registry cannot call back
    /// into its exported functions.
    ///
    /// A new token address is probed with the read-only SEP-41 call
    /// `balance(registry)` before it is stored. An address that does not answer
    /// that call is rejected with `InvalidTokenInterface`, writes nothing and
    /// publishes no event. The probe moves no tokens. It is only an interface
    /// smoke test: a contract that implements `balance` can still fail or behave
    /// badly on `transfer`, and every deposit, payout and refund still checks
    /// exact balance deltas at transfer time.
    ///
    /// Repeating the call with the token that is already configured is a **no-op**:
    /// nothing is written, the instance TTL is not extended, the probe is
    /// skipped and no `escrow_token_set` event is published, so an idempotent
    /// retry can never be mistaken for a token migration. The no-op is decided
    /// *after* `require_auth()` and the stored-admin check, so it cannot be used
    /// to probe or bypass either of them.
    pub fn set_token(env: Env, admin: Address, token: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;

        // Reject self-reference before the no-op check, probe or any write.
        if token == env.current_contract_address() {
            return Err(Error::InvalidToken);
        }

        // Guard the early return with the authorization above: an unauthorized
        // caller must still get `Unauthorized`, never a silent `Ok(())`.
        if storage::get_token(&env) == Some(token.clone()) {
            return Ok(());
        }
        if storage::escrow_token_locked(&env) {
            return Err(Error::EscrowTokenLocked);
        }

        // Read-only SEP-41 probe: proves the address exports a working
        // `balance(Address) -> i128`. It moves no tokens and writes nothing on
        // failure, because it runs before `storage::set_token`.
        if token::Client::new(&env, &token)
            .try_balance(&env.current_contract_address())
            .is_err()
        {
            return Err(Error::InvalidTokenInterface);
        }

        storage::set_token(&env, &token);
        storage::extend_instance_ttl(&env);
        EscrowTokenSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
            token: token.clone(),
        }
        .publish(&env);
        Ok(())
    }

    /// Propose a protocol fee change. Admin only.
    ///
    /// Deprecated migration entry point: this call now queues the change for
    /// [`FEE_CHANGE_DELAY_SECS`] and does not change the active fee immediately.
    pub fn set_protocol_fee(
        env: Env,
        admin: Address,
        fee_bps: u32,
        fee_recipient: Option<Address>,
    ) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;

        if fee_bps > MAX_PROTOCOL_FEE_BPS {
            return Err(Error::FeeTooHigh);
        }
        if fee_bps > 0 && fee_recipient.is_none() {
            return Err(Error::FeeRecipientNotSet);
        }
        if fee_recipient
            .as_ref()
            .is_some_and(|recipient| recipient == &env.current_contract_address())
        {
            return Err(Error::InvalidFeeRecipient);
        }

        storage::set_protocol_fee_bps(&env, fee_bps);
        storage::set_fee_recipient(&env, fee_recipient.clone());
        storage::extend_instance_ttl(&env);
        ProtocolFeeSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            fee_bps,
            fee_recipient,
        }
        .publish(&env);
        Ok(())
    }

    /// Queue a protocol fee and recipient change behind a 24-hour delay.
    pub fn propose_protocol_fee(
        env: Env,
        admin: Address,
        fee_bps: u32,
        fee_recipient: Option<Address>,
    ) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;

        if fee_bps > MAX_PROTOCOL_FEE_BPS {
            return Err(Error::FeeTooHigh);
        }
        if fee_bps > 0 && fee_recipient.is_none() {
            return Err(Error::FeeRecipientNotSet);
        }
        if fee_recipient
            .as_ref()
            .is_some_and(|recipient| recipient == &env.current_contract_address())
        {
            return Err(Error::InvalidFeeRecipient);
        }
        let execute_after = env
            .ledger()
            .timestamp()
            .checked_add(FEE_CHANGE_DELAY_SECS)
            .ok_or(Error::Overflow)?;
        storage::set_pending_protocol_fee(
            &env,
            &PendingProtocolFee {
                fee_bps,
                fee_recipient: fee_recipient.clone(),
                execute_after,
            },
        );
        storage::extend_instance_ttl(&env);
        ProtocolFeeProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            fee_bps,
            fee_recipient,
            execute_after,
        }
        .publish(&env);
        Ok(())
    }

    /// Cancel a pending protocol fee change. Admin only.
    pub fn cancel_protocol_fee(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;
        let pending = storage::get_pending_protocol_fee(&env).ok_or(Error::NoPendingProtocolFee)?;
        storage::remove_pending_protocol_fee(&env);
        storage::extend_instance_ttl(&env);
        ProtocolFeeCanceled {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            fee_bps: pending.fee_bps,
            fee_recipient: pending.fee_recipient,
        }
        .publish(&env);
        Ok(())
    }

    /// Execute a protocol fee change after the mandatory delay. Admin only.
    pub fn execute_protocol_fee(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;
        let pending = storage::get_pending_protocol_fee(&env).ok_or(Error::NoPendingProtocolFee)?;
        if env.ledger().timestamp() < pending.execute_after {
            return Err(Error::ProtocolFeeDelayNotElapsed);
        }
        storage::set_protocol_fee_bps(&env, pending.fee_bps);
        storage::set_fee_recipient(&env, pending.fee_recipient.clone());
        storage::remove_pending_protocol_fee(&env);
        storage::extend_instance_ttl(&env);
        ProtocolFeeExecuted {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            fee_bps: pending.fee_bps,
            fee_recipient: pending.fee_recipient,
        }
        .publish(&env);
        Ok(())
    }

    /// Set or clear the cap on the total value held in escrow. Admin only.
    ///
    /// `Some(cap)` makes [`KeyLeaseRegistry::create_lease`] and every other
    /// lease-creation path reject, with [`Error::EscrowCapExceeded`] and before
    /// any token transfer, a lease whose deposit would push
    /// [`KeyLeaseRegistry::total_locked`] above `cap`. `None` removes the cap.
    ///
    /// The cap must be positive and may not be set below the value already
    /// locked ([`Error::InvalidEscrowCap`]): lowering it under live escrow
    /// would leave the registry permanently over its own limit. To freeze new
    /// leases entirely, use [`KeyLeaseRegistry::pause`] instead. Existing
    /// leases are never affected by the cap.
    pub fn set_escrow_cap(env: Env, admin: Address, cap: Option<i128>) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;

        if let Some(cap) = cap {
            if cap <= 0 || cap < storage::total_locked(&env) {
                return Err(Error::InvalidEscrowCap);
            }
        }
        storage::set_escrow_cap(&env, cap);
        storage::extend_instance_ttl(&env);
        EscrowCapSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            cap,
        }
        .publish(&env);
        Ok(())
    }

    /// Queue a Wasm upgrade behind the mandatory [`UPGRADE_DELAY_SECS`] delay.
    ///
    /// Admin only. `new_wasm_hash` is the hash produced by
    /// `stellar contract upload`. A new proposal replaces a pending one and
    /// restarts the delay, so the exit window can never be shortened. The hash
    /// and the execution ledger timestamp are stored and reported by
    /// [`UpgradeProposed`]; clients can read them with
    /// [`KeyLeaseRegistry::get_pending_upgrade`]. An all-zero hash is rejected
    /// with [`Error::InvalidWasmHash`] before anything is stored or published,
    /// so a placeholder cannot occupy the pending slot for 24 hours.
    ///
    /// The upgrade entry points are deliberately **not** gated on the schema
    /// check: if an upgrade installs the wrong Wasm (for example an older
    /// schema, which stops the registry with `SchemaVersionUnsupported`), the
    /// admin must still be able to propose and execute the right one. After an
    /// upgrade that raises the schema, every state-changing entry point returns
    /// `SchemaMigrationRequired` until [`KeyLeaseRegistry::migrate`] runs.
    pub fn propose_upgrade(
        env: Env,
        admin: Address,
        new_wasm_hash: BytesN<32>,
    ) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        if new_wasm_hash == BytesN::from_array(&env, &[0u8; 32]) {
            return Err(Error::InvalidWasmHash);
        }

        let execute_after = env
            .ledger()
            .timestamp()
            .checked_add(UPGRADE_DELAY_SECS)
            .ok_or(Error::Overflow)?;
        storage::set_pending_upgrade(
            &env,
            &PendingUpgrade {
                new_wasm_hash: new_wasm_hash.clone(),
                execute_after,
            },
        );
        storage::extend_instance_ttl(&env);
        UpgradeProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
            new_wasm_hash,
            execute_after,
        }
        .publish(&env);
        Ok(())
    }

    /// Drop a pending upgrade so it can never be executed. Admin only.
    ///
    /// Emits [`UpgradeCancelled`] with the abandoned hash. Cancelling when no
    /// proposal is pending fails with [`Error::NoPendingUpgrade`].
    pub fn cancel_upgrade(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;

        let pending = storage::get_pending_upgrade(&env).ok_or(Error::NoPendingUpgrade)?;
        storage::remove_pending_upgrade(&env);
        storage::extend_instance_ttl(&env);
        UpgradeCancelled {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
            new_wasm_hash: pending.new_wasm_hash,
        }
        .publish(&env);
        Ok(())
    }

    /// Install the pending Wasm, but only once the delay has elapsed. Admin only.
    ///
    /// Before execution, `ledger.timestamp()` must have reached the
    /// `execute_after` recorded at proposal time; an early call fails with
    /// [`Error::UpgradeDelayNotElapsed`]. The proposal is consumed atomically
    /// with the install and [`ContractUpgraded`] reports both the installed hash
    /// and the ledger timestamp that had to be reached.
    ///
    /// The contract id stays the same; storage, balances and in-flight leases
    /// are preserved, which is why a layout change must bump [`SCHEMA_VERSION`]
    /// and ship a migration.
    pub fn execute_upgrade(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;

        let pending = storage::get_pending_upgrade(&env).ok_or(Error::NoPendingUpgrade)?;
        if env.ledger().timestamp() < pending.execute_after {
            return Err(Error::UpgradeDelayNotElapsed);
        }

        // Persist the consumed proposal and publish the event before handing
        // control to the deployer. A failing install reverts the whole
        // transaction, so no event or storage change can outlive it.
        storage::remove_pending_upgrade(&env);
        storage::extend_instance_ttl(&env);
        ContractUpgraded {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
            new_wasm_hash: pending.new_wasm_hash.clone(),
            execute_after: pending.execute_after,
        }
        .publish(&env);
        env.deployer()
            .update_current_contract_wasm(pending.new_wasm_hash);
        Ok(())
    }

    /// Migrate stored data to [`SCHEMA_VERSION`] and lift the post-upgrade
    /// stop. Admin only. Returns the schema version now in force.
    ///
    /// Runs every step from the stored version up to the code's version, then
    /// stamps the new version, all in one transaction: either the whole path
    /// applies or nothing does. Steps are bounded (see `storage::migrate_step`),
    /// so a migration never iterates over leases or services.
    ///
    /// - **Auth:** `admin`, which must be the stored admin.
    /// - **Already current:** no-op; nothing is written and no event is
    ///   published, so it is safe to call after every upgrade.
    /// - **Stored schema newer than this Wasm:** `SchemaVersionUnsupported`;
    ///   the upgrade was a downgrade and must be rolled back, not migrated.
    /// - **Events:** `schema_migrated { admin, from_version, to_version }`.
    /// - **Errors:** `NotInitialized`, `Unauthorized`,
    ///   `SchemaVersionUnsupported`.
    pub fn migrate(env: Env, admin: Address) -> Result<u32, Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        let from = storage::stored_schema_version(&env).ok_or(Error::NotInitialized)?;
        if from == SCHEMA_VERSION {
            return Ok(SCHEMA_VERSION);
        }
        if from > SCHEMA_VERSION {
            return Err(Error::SchemaVersionUnsupported);
        }

        // Bounded by the compile-time distance between two schema versions.
        for version in from..SCHEMA_VERSION {
            storage::migrate_step(&env, version)?;
        }
        storage::set_schema_version(&env, SCHEMA_VERSION);
        storage::extend_instance_ttl(&env);
        SchemaMigrated {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            from_version: from,
            to_version: SCHEMA_VERSION,
        }
        .publish(&env);
        Ok(SCHEMA_VERSION)
    }

    // -----------------------------------------------------------------------
    // Admin rotation
    // -----------------------------------------------------------------------

    /// Propose `new_admin` as the next registry admin and return the ledger
    /// timestamp at which the proposal expires.
    ///
    /// This is the first half of a two-step hand-over; nothing changes until
    /// `new_admin` calls [`KeyLeaseRegistry::accept_admin`] before `expires_at`
    /// (`now + ADMIN_TRANSFER_WINDOW_SECS`). Splitting the hand-over means the
    /// current admin's authorization alone can never move the role, and the
    /// successor's authorization alone can never claim it.
    ///
    /// - **Auth:** `admin`, which must be the stored admin.
    /// - **Preconditions:** `new_admin` differs from the current admin.
    /// - **Effects:** stores (or replaces) the single pending proposal and
    ///   extends the instance TTL.
    /// - **Events:** `admin_transfer_proposed`.
    /// - **Errors:** `NotInitialized`, `Unauthorized`, `InvalidAdmin`, `Overflow`,
    ///   `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
    pub fn propose_admin(env: Env, admin: Address, new_admin: Address) -> Result<u64, Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;
        if new_admin == admin {
            return Err(Error::InvalidAdmin);
        }

        let now = env.ledger().timestamp();
        let expires_at = now
            .checked_add(ADMIN_TRANSFER_WINDOW_SECS)
            .ok_or(Error::Overflow)?;
        storage::set_pending_admin(
            &env,
            &PendingAdminTransfer {
                proposed_by: admin.clone(),
                new_admin: new_admin.clone(),
                proposed_at: now,
                expires_at,
            },
        );
        storage::extend_instance_ttl(&env);
        AdminTransferProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            new_admin,
            expires_at,
        }
        .publish(&env);
        Ok(expires_at)
    }

    /// Withdraw the pending admin transfer. Admin only.
    ///
    /// Works whether or not the proposal has expired, so a stale proposal can
    /// always be cleared explicitly.
    ///
    /// - **Auth:** `admin`, which must be the stored admin.
    /// - **Preconditions:** a proposal is pending.
    /// - **Effects:** removes the proposal and extends the instance TTL.
    /// - **Events:** `admin_transfer_canceled`.
    /// - **Errors:** `NotInitialized`, `Unauthorized`, `NoPendingAdminTransfer`,
    ///   `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
    pub fn cancel_admin_transfer(env: Env, admin: Address) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;
        storage::check_schema(&env)?;
        let pending = storage::get_pending_admin(&env).ok_or(Error::NoPendingAdminTransfer)?;

        storage::clear_pending_admin(&env);
        storage::extend_instance_ttl(&env);
        AdminTransferCanceled {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
            new_admin: pending.new_admin,
        }
        .publish(&env);
        Ok(())
    }

    /// Accept a pending admin transfer and become the registry admin.
    ///
    /// The second half of the hand-over started by [`KeyLeaseRegistry::propose_admin`].
    /// Together the two calls require authorization from both the outgoing and
    /// the incoming admin, so no third party can take over the registry, and a
    /// mistyped or unreachable successor simply never accepts.
    ///
    /// - **Auth:** `new_admin`, which must be the proposed address.
    /// - **Preconditions:** a proposal is pending, it names `new_admin`, it was
    ///   made by the admin still in office, and `now < expires_at`.
    /// - **Effects:** stores `new_admin` as admin, clears the proposal and
    ///   extends the instance TTL. The previous admin loses every admin right in
    ///   the same transaction.
    /// - **Events:** `admin_transfer_accepted`.
    /// - **Errors:** `NotInitialized`, `NoPendingAdminTransfer`, `Unauthorized`,
    ///   `AdminTransferExpired`, `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
    pub fn accept_admin(env: Env, new_admin: Address) -> Result<(), Error> {
        new_admin.require_auth();
        let current = storage::get_admin(&env).ok_or(Error::NotInitialized)?;
        storage::check_schema(&env)?;
        let pending = storage::get_pending_admin(&env).ok_or(Error::NoPendingAdminTransfer)?;

        // Only the named successor may accept, and only a proposal made by the
        // admin still in office counts. The second check cannot fail through
        // this contract's own entry points (acceptance clears the proposal),
        // but it keeps a proposal carried across an upgrade from outliving the
        // admin that made it.
        if pending.new_admin != new_admin || pending.proposed_by != current {
            return Err(Error::Unauthorized);
        }
        if env.ledger().timestamp() >= pending.expires_at {
            return Err(Error::AdminTransferExpired);
        }

        storage::set_admin(&env, &new_admin);
        storage::clear_pending_admin(&env);
        storage::extend_instance_ttl(&env);
        AdminTransferAccepted {
            schema_version: EVENT_SCHEMA_VERSION,
            previous_admin: current,
            new_admin,
        }
        .publish(&env);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Services
    // -----------------------------------------------------------------------

    /// Publish a new leasable service and return its `service_id`.
    ///
    /// `rate_per_call` is denominated in the escrow token's smallest unit and
    /// must be in `1..=MAX_RATE_PER_CALL`. `endpoint_hash` commits to the
    /// off-chain endpoint descriptor.
    pub fn register_service(
        env: Env,
        provider: Address,
        rate_per_call: i128,
        endpoint_hash: BytesN<32>,
    ) -> Result<u64, Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }

        if rate_per_call <= 0 {
            return Err(Error::InvalidRate);
        }
        // The bound is checked here, where a listing is made, rather than at
        // lease time: a consumer should not be able to be quoted a price whose
        // deposit cannot be computed, and a provider should not be able to
        // advertise a service no lease can fund.
        if rate_per_call > MAX_RATE_PER_CALL {
            return Err(Error::RateTooHigh);
        }
        // An all-zero digest commits to nothing, so it cannot be a real
        // endpoint commitment. Reject it here, where the listing is made, so
        // no service is ever stored with an unattested descriptor.
        if endpoint_hash == BytesN::from_array(&env, &[0u8; 32]) {
            return Err(Error::InvalidEndpointHash);
        }

        let service_id = storage::next_service_id(&env)?;
        let service = Service {
            service_id,
            provider: provider.clone(),
            rate_per_call,
            is_active: true,
            endpoint_hash: endpoint_hash.clone(),
        };
        storage::save_service(&env, &service);
        storage::extend_instance_ttl(&env);
        ServiceRegistered {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            rate_per_call,
            endpoint_hash,
        }
        .publish(&env);

        Ok(service_id)
    }

    /// Activate or deactivate a service. Only the owning provider may call this.
    ///
    /// Existing leases remain valid; deactivation only blocks *new* leases.
    ///
    /// Setting the status the service already has is an accepted, idempotent
    /// write rather than an error, so a client may safely retry after a timeout.
    /// Each successful call publishes [`ServiceStatusChanged`], including
    /// a repeat with the same value: the event is the caller's confirmation that
    /// the write landed, and the payload always states the stored status.
    pub fn set_service_active(
        env: Env,
        provider: Address,
        service_id: u64,
        is_active: bool,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }

        let mut service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        if storage::is_service_retired(&env, service_id) {
            return Err(Error::ServiceRetired);
        }
        service.is_active = is_active;
        storage::save_service(&env, &service);
        ServiceStatusChanged {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            is_active,
        }
        .publish(&env);
        Ok(())
    }

    /// Permanently retire a service. Existing leases keep their settlement,
    /// challenge, cancellation and revocation paths; no new lease or service
    /// configuration change is accepted after this point. Repeating the call
    /// is an idempotent success that republishes the retirement event.
    pub fn retire_service(env: Env, provider: Address, service_id: u64) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let mut service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        service.is_active = false;
        storage::retire_service(&env, service_id);
        storage::save_service(&env, &service);
        ServiceRetired {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
        }
        .publish(&env);
        Ok(())
    }

    /// Whether the service has been permanently retired. Pure view.
    pub fn is_service_retired(env: Env, service_id: u64) -> Result<bool, Error> {
        let _ = storage::get_service(&env, service_id)?;
        Ok(storage::is_service_retired(&env, service_id))
    }

    /// Update the rate_per_call and/or endpoint_hash for a service.
    /// Only the owning provider may call this.
    ///
    /// Existing leases keep their original rate — `locked_deposit` is escrowed
    /// at the old rate and is not altered. Only *new* leases will use the
    /// updated rate.
    ///
    /// Combined update for both `rate_per_call` and `endpoint_hash`.
    /// Prefer [`KeyLeaseRegistry::set_service_rate`] or
    /// [`KeyLeaseRegistry::set_service_endpoint`] when changing only one field.
    ///
    /// Non-positive `rate_per_call` values are rejected with `Error::InvalidRate`.
    /// Values above [`MAX_RATE_PER_CALL`] are rejected with `Error::RateTooHigh`,
    /// so an update cannot publish a price the listing path would have refused.
    /// An all-zero `endpoint_hash` is rejected with `Error::InvalidEndpointHash`,
    /// matching the registration path; the check runs before any write or event.
    pub fn update_service(
        env: Env,
        provider: Address,
        service_id: u64,
        rate_per_call: i128,
        endpoint_hash: BytesN<32>,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;
        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }

        let mut service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        if storage::is_service_retired(&env, service_id) {
            return Err(Error::ServiceRetired);
        }
        if rate_per_call <= 0 {
            return Err(Error::InvalidRate);
        }
        if rate_per_call > MAX_RATE_PER_CALL {
            return Err(Error::RateTooHigh);
        }
        if endpoint_hash.to_array() == [0u8; 32] {
            return Err(Error::InvalidEndpointHash);
        }
        service.rate_per_call = rate_per_call;
        service.endpoint_hash = endpoint_hash.clone();
        storage::save_service(&env, &service);
        ServiceRateUpdated {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            rate_per_call,
            endpoint_hash,
        }
        .publish(&env);
        Ok(())
    }

    /// Update only a service's `endpoint_hash` commitment.
    /// Only the owning provider may call this.
    pub fn set_service_endpoint(
        env: Env,
        provider: Address,
        service_id: u64,
        endpoint_hash: BytesN<32>,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let mut service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        service.endpoint_hash = endpoint_hash.clone();
        storage::save_service(&env, &service);
        ServiceEndpointUpdated {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            endpoint_hash,
        }
        .publish(&env);
        Ok(())
    }

    /// Update only a service's `rate_per_call`.
    /// Only the owning provider may call this.
    pub fn set_service_rate(
        env: Env,
        provider: Address,
        service_id: u64,
        rate_per_call: i128,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let mut service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        if rate_per_call <= 0 {
            return Err(Error::InvalidRate);
        }
        if rate_per_call > MAX_RATE_PER_CALL {
            return Err(Error::RateTooHigh);
        }
        service.rate_per_call = rate_per_call;
        storage::save_service(&env, &service);
        ServiceRateChanged {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            rate_per_call,
        }
        .publish(&env);
        Ok(())
    }

    /// Opt a service into, out of, or onto a different settlement attestor.
    /// Only the owning provider may call this.
    ///
    /// `attestor` is an ed25519 public key. An all-zero key is rejected with
    /// [`Error::InvalidAttestorKey`] because it cannot verify any Ed25519
    /// signature. Once set, this service's leases can
    /// only be settled through [`KeyLeaseRegistry::settle_lease_attested`] with a payload
    /// signed by that key; [`KeyLeaseRegistry::settle_lease`] fails with
    /// `AttestationRequired`. Passing `None` removes the requirement and restores
    /// the default trust model, so the no-attestor mode is one call away at all
    /// times.
    ///
    /// Opting in or out takes effect for **every** unsettled lease of the
    /// service, not only for leases created afterwards: the requirement lives on
    /// the service, so a provider that mints leases and then opts in must have
    /// those leases attested too (or let the consumer reclaim them after the
    /// grace window). Opting out is the reverse and is always permitted, which
    /// means a provider cannot strand a lease behind an attestor that stops
    /// answering: it can, and eventually must, choose between attesting and
    /// dropping the requirement.
    ///
    /// The attestor is chosen by the provider, so this is a self-binding
    /// commitment rather than a protocol-level guarantee; a consumer should read
    /// `get_service_attestor` before leasing if it wants one.
    pub fn set_service_attestor(
        env: Env,
        provider: Address,
        service_id: u64,
        attestor: Option<BytesN<32>>,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;
        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }

        let service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        if storage::is_service_retired(&env, service_id) {
            return Err(Error::ServiceRetired);
        }

        if let Some(ref key) = attestor {
            if key.to_array() == [0u8; 32] {
                return Err(Error::InvalidAttestorKey);
            }
        }

        storage::set_service_attestor(&env, service_id, attestor.as_ref());
        ServiceAttestorSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            attestor,
        }
        .publish(&env);
        Ok(())
    }

    /// Configure, rotate, or clear an M-of-N threshold attestor set for a service.
    /// Only the owning provider may call this.
    ///
    /// When `Some(config)` is set, settling any unsettled lease of this service
    /// requires at least `config.threshold` distinct valid Ed25519 signatures
    /// from keys in `config.attestors` via
    /// [`KeyLeaseRegistry::settle_lease_threshold_attested`]. Both plain
    /// [`KeyLeaseRegistry::settle_lease`] and single-key
    /// [`KeyLeaseRegistry::settle_lease_attested`] fail with
    /// `AttestationRequired`.
    ///
    /// Rotating or clearing the set takes effect immediately for every unsettled
    /// lease of the service. Passing `None` clears the threshold requirement.
    pub fn set_service_attestors(
        env: Env,
        provider: Address,
        service_id: u64,
        config: Option<AttestorSet>,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        if storage::is_service_retired(&env, service_id) {
            return Err(Error::ServiceRetired);
        }

        if let Some(ref cfg) = config {
            validate_attestor_set(cfg)?;
        }

        storage::set_service_attestors(&env, service_id, config.as_ref());
        ServiceAttestorsSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            config,
        }
        .publish(&env);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Leases
    // -----------------------------------------------------------------------

    /// Configure or clear per-service maximum calls and duration for new leases.
    pub fn set_service_limits(
        env: Env,
        provider: Address,
        service_id: u64,
        max_calls: u32,
        max_duration_secs: u64,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        if storage::is_service_retired(&env, service_id) {
            return Err(Error::ServiceRetired);
        }
        if max_duration_secs > MAX_LEASE_DURATION_SECS {
            return Err(Error::DurationTooLong);
        }

        let limits = ServiceLimits {
            max_calls,
            max_duration_secs,
        };
        storage::set_service_limits(&env, service_id, &limits);

        ServiceLimitsSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            max_calls,
            max_duration_secs,
        }
        .publish(&env);

        Ok(())
    }

    /// Read a service's configured lease limits (zeros mean unset / protocol default).
    pub fn get_service_limits(env: Env, service_id: u64) -> Result<ServiceLimits, Error> {
        let _ = storage::get_service(&env, service_id)?;
        Ok(storage::get_service_limits(&env, service_id))
    }

    /// Set or clear the per-consumer cap on simultaneously unsettled leases for
    /// a service. Only the owning provider may call this. `None` clears the cap
    /// and restores the default of no limit; `Some(limit)` must be positive.
    ///
    /// The cap counts leases that are not yet settled or revoked. Settling,
    /// revoking, cancelling or resolving a lease frees a slot. Enforcement
    /// happens in [`KeyLeaseRegistry::create_lease`] and
    /// [`KeyLeaseRegistry::create_lease_for`], returning
    /// [`Error::OpenLeaseLimitExceeded`] once the consumer holds the limit.
    pub fn set_service_open_lease_limit(
        env: Env,
        provider: Address,
        service_id: u64,
        max_open_leases: Option<u32>,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let service = storage::get_service(&env, service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }
        if storage::is_service_retired(&env, service_id) {
            return Err(Error::ServiceRetired);
        }
        if matches!(max_open_leases, Some(0)) {
            return Err(Error::InvalidOpenLeaseLimit);
        }

        storage::set_service_open_lease_limit(&env, service_id, max_open_leases);
        ServiceOpenLeaseLimitSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider,
            max_open_leases,
        }
        .publish(&env);
        Ok(())
    }

    /// Read a service's per-consumer open-lease cap (`None` means no cap).
    pub fn get_service_open_lease_limit(env: Env, service_id: u64) -> Result<Option<u32>, Error> {
        let _ = storage::get_service(&env, service_id)?;
        Ok(storage::get_service_open_lease_limit(&env, service_id))
    }

    /// Lock a deposit and mint a time-bound lease.
    ///
    /// Transfers exactly `rate_per_call * requested_calls` of the escrow token
    /// from `consumer` into the registry, and records a lease that expires at
    /// `ledger.timestamp() + duration_secs`. Tokens with non-exact transfer
    /// semantics are rejected. Requires `consumer` auth.
    ///
    /// `duration_secs` must be in `1..=MAX_LEASE_DURATION_SECS`. The upper bound
    /// is a Soroban storage constraint: the lease's persistent entry is extended
    /// for the whole term plus the grace window, so a longer lease could be
    /// evicted while escrow is still locked.
    ///
    /// The resulting `rate_per_call * requested_calls` deposit must not exceed
    /// `MAX_LEASE_DEPOSIT`; the bound is checked before the escrow token is
    /// called, so an over-large lease moves nothing.
    ///
    /// Returns the new `lease_id`.
    pub fn create_lease(
        env: Env,
        consumer: Address,
        service_id: u64,
        requested_calls: u32,
        duration_secs: u64,
    ) -> Result<u64, Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;

        mint_lease(
            &env,
            &consumer,
            service_id,
            requested_calls,
            duration_secs,
            BytesN::from_array(&env, &[0u8; 32]),
        )
    }

    /// Lock a deposit and mint a lease carrying a consumer-chosen reference
    /// hash for reconciliation (for example a digest of an invoice or order
    /// id), so the lease can be bound to an off-chain record without a
    /// separate mapping. Identical to [`KeyLeaseRegistry::create_lease`]
    /// except `reference_hash` is stored on the lease, returned by
    /// `get_lease`, and emitted in `lease_created`. An all-zero hash means
    /// no reference, exactly as a plain `create_lease` lease reports.
    /// Requires `consumer` auth. Returns the new `lease_id`.
    pub fn create_lease_with_reference(
        env: Env,
        consumer: Address,
        service_id: u64,
        requested_calls: u32,
        duration_secs: u64,
        reference_hash: BytesN<32>,
    ) -> Result<u64, Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;

        mint_lease(
            &env,
            &consumer,
            service_id,
            requested_calls,
            duration_secs,
            reference_hash,
        )
    }

    /// Mint a lease for `consumer`, submitted and co-signed by `delegate`.
    ///
    /// This is the cold-storage path: an integration service that runs on a
    /// schedule can top up a lease without ever holding the consumer's spending
    /// key.
    ///
    /// **Both** the delegate and the consumer must authorize the call, and what
    /// each is signing for is fixed by this contract's design:
    ///
    /// * **Debit:** the deposit leaves the *consumer's* token balance, never
    ///   the delegate's. The registry calls `transfer(consumer → contract,
    ///   rate × calls)`, and the SEP-41 token itself requires the consumer's
    ///   signature for that withdrawal — which is exactly why the consumer has
    ///   to co-sign here.
    /// * **Refund and ownership:** the lease is recorded against the consumer
    ///   (`Lease.consumer`), so every later `settle_lease` refund and every
    ///   `revoke_expired_lease` goes to the consumer. The delegate is not
    ///   stored on the lease and gains no claim on it; its only role is to pay
    ///   the transaction fee.
    ///
    /// A delegate that acts without the consumer's signature is rejected before
    /// any state is written, so it cannot lock funds it does not own. Smart
    /// wallet (multisig) consumer accounts work as `consumer` unchanged: their
    /// own `__check_auth` decides that the signature set is satisfied.
    ///
    /// Returns the new `lease_id`.
    pub fn create_lease_for(
        env: Env,
        delegate: Address,
        consumer: Address,
        service_id: u64,
        requested_calls: u32,
        duration_secs: u64,
    ) -> Result<u64, Error> {
        delegate.require_auth();
        consumer.require_auth();
        storage::check_schema(&env)?;

        let lease_id = mint_lease(
            &env,
            &consumer,
            service_id,
            requested_calls,
            duration_secs,
            BytesN::from_array(&env, &[0u8; 32]),
        )?;

        LeaseDelegated {
            lease_id,
            schema_version: EVENT_SCHEMA_VERSION,
            delegate,
            consumer,
        }
        .publish(&env);

        Ok(lease_id)
    }

    /// Mint a lease for `consumer` carrying a reference hash, submitted and
    /// co-signed by `delegate`. Identical to
    /// [`KeyLeaseRegistry::create_lease_for`] plus the `reference_hash`
    /// semantics of [`KeyLeaseRegistry::create_lease_with_reference`]: the
    /// consumer's balance is debited, the consumer owns the refund path, and
    /// the hash is stored on the lease and emitted in `lease_created`.
    /// Both `delegate` and `consumer` must authorize. Returns the new
    /// `lease_id`.
    pub fn create_lease_for_with_reference(
        env: Env,
        delegate: Address,
        consumer: Address,
        service_id: u64,
        requested_calls: u32,
        duration_secs: u64,
        reference_hash: BytesN<32>,
    ) -> Result<u64, Error> {
        delegate.require_auth();
        consumer.require_auth();
        storage::check_schema(&env)?;

        let lease_id = mint_lease(
            &env,
            &consumer,
            service_id,
            requested_calls,
            duration_secs,
            reference_hash,
        )?;

        LeaseDelegated {
            lease_id,
            schema_version: EVENT_SCHEMA_VERSION,
            delegate,
            consumer,
        }
        .publish(&env);

        Ok(lease_id)
    }

    /// Request an early cancellation of an active lease. Requires consumer auth.
    ///
    /// The consumer is asking the provider to release the unused balance now
    /// instead of waiting for expiry and the full grace window. The request
    /// alone moves no funds and changes no balances; the provider decides by
    /// calling [`KeyLeaseRegistry::approve_early_cancel`] or [`KeyLeaseRegistry::reject_early_cancel`].
    ///
    /// Only an unsettled, unexpired lease can be cancelled early, and a lease
    /// can have at most one pending request. The consumer may withdraw the
    /// request with [`KeyLeaseRegistry::withdraw_early_cancel`].
    pub fn request_early_cancel(env: Env, consumer: Address, lease_id: u64) -> Result<(), Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;
        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        if lease.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        if lease.settled {
            return Err(Error::LeaseAlreadySettled);
        }

        let now = env.ledger().timestamp();
        if now >= lease.expires_at {
            return Err(Error::LeaseExpired);
        }
        if storage::get_cancel_request(&env, lease_id).is_some() {
            return Err(Error::CancellationAlreadyRequested);
        }

        storage::save_cancel_request(
            &env,
            &CancelRequest {
                lease_id,
                requested_at: now,
                expires_at: now
                    .checked_add(CANCEL_REQUEST_VALIDITY_SECS)
                    .ok_or(Error::Overflow)?,
            },
        );

        LeaseCancellationRequested {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer,
        }
        .publish(&env);

        Ok(())
    }

    /// Withdraw a pending early-cancellation request. Requires consumer auth.
    pub fn withdraw_early_cancel(env: Env, consumer: Address, lease_id: u64) -> Result<(), Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        if lease.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        if let Some(request) = storage::peek_cancel_request(&env, lease_id) {
            if env.ledger().timestamp() >= request.expires_at {
                storage::remove_cancel_request(&env, lease_id);
                return Err(Error::CancellationExpired);
            }
        }
        if storage::get_cancel_request(&env, lease_id).is_none() {
            return Err(Error::CancellationNotRequested);
        }

        storage::remove_cancel_request(&env, lease.lease_id);

        LeaseCancellationWithdrawn {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer,
        }
        .publish(&env);

        Ok(())
    }

    /// Decline a pending early-cancellation request. Requires the service
    /// provider's auth; the lease stays active and unchanged.
    pub fn reject_early_cancel(env: Env, provider: Address, lease_id: u64) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        require_lease_provider(&env, &lease, &provider)?;

        if let Some(request) = storage::peek_cancel_request(&env, lease_id) {
            if env.ledger().timestamp() >= request.expires_at {
                storage::remove_cancel_request(&env, lease_id);
                return Err(Error::CancellationExpired);
            }
        }
        if storage::get_cancel_request(&env, lease_id).is_none() {
            return Err(Error::CancellationNotRequested);
        }

        storage::remove_cancel_request(&env, lease.lease_id);

        LeaseCancellationRejected {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider,
        }
        .publish(&env);

        Ok(())
    }

    /// Approve an early cancellation and release the refund immediately.
    /// Requires the service provider's auth.
    ///
    /// The provider reports the `verified_calls` it actually served for the
    /// lease. The payout is `verified_calls * rate_per_call` and the refund is
    /// `locked_deposit - payout`, which is exactly the unused-call amount at the
    /// stored rate. Both amounts are integers in the token's smallest unit, so
    /// there is no rounding. The lease is settled in the same transaction, so it
    /// cannot be settled or revoked again.
    ///
    /// A service with a single attestor or an attestor set must use
    /// [`KeyLeaseRegistry::approve_early_cancel_attested`] or
    /// [`KeyLeaseRegistry::approve_early_cancel_threshold`]; this
    /// plain path is rejected with [`Error::AttestationRequired`] so the
    /// provider cannot bypass attestation by routing a payout through an
    /// early cancellation.
    pub fn approve_early_cancel(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        if storage::get_service_attestor(&env, lease.service_id).is_some()
            || storage::get_service_attestors(&env, lease.service_id).is_some()
        {
            return Err(Error::AttestationRequired);
        }
        Self::_approve_early_cancel_body(env, provider, lease, verified_calls)
    }

    /// Approve an early cancellation with a signed usage attestation. Requires
    /// provider auth.
    ///
    /// The attestation is checked exactly as in
    /// [`KeyLeaseRegistry::settle_lease_attested`] before any state change or
    /// token transfer; every rule of
    /// [`KeyLeaseRegistry::approve_early_cancel`] then applies.
    pub fn approve_early_cancel_attested(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
        attestation: UsageAttestation,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        verify_attestation(&env, &lease, verified_calls, &attestation)?;
        Self::_approve_early_cancel_body(env, provider, lease, verified_calls)
    }

    /// Approve an early cancellation with an M-of-N threshold usage
    /// attestation. Requires provider auth.
    ///
    /// The attestation is checked exactly as in
    /// [`KeyLeaseRegistry::settle_lease_threshold_attested`] before any state
    /// change or token transfer.
    pub fn approve_early_cancel_threshold(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
        attestation: ThresholdUsageAttestation,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        verify_threshold_attestation(&env, &lease, verified_calls, &attestation)?;
        Self::_approve_early_cancel_body(env, provider, lease, verified_calls)
    }

    /// Shared early-cancel approval after any attestation check.
    fn _approve_early_cancel_body(
        env: Env,
        provider: Address,
        mut lease: Lease,
        verified_calls: u32,
    ) -> Result<(), Error> {
        let lease_id = lease.lease_id;
        require_lease_provider(&env, &lease, &provider)?;
        if lease.settled {
            return Err(Error::LeaseAlreadySettled);
        }
        if let Some(request) = storage::peek_cancel_request(&env, lease_id) {
            if env.ledger().timestamp() >= request.expires_at {
                storage::remove_cancel_request(&env, lease_id);
                return Err(Error::CancellationExpired);
            }
        }
        if storage::get_cancel_request(&env, lease_id).is_none() {
            return Err(Error::CancellationNotRequested);
        }
        let preview = early_cancel_split(&env, &lease, verified_calls)?;
        let (payout, refund) = (preview.payout, preview.refund);

        // checks-effects-interactions: settle the lease and clear the request
        // before any token transfer.
        lease.used_calls = verified_calls;
        lease.settled = true;
        storage::save_lease(&env, &lease);
        storage::decrement_open_leases(&env, lease.service_id, &lease.consumer);
        storage::remove_cancel_request(&env, lease.lease_id);
        storage::remove_pending_lease_transfer(&env, lease.lease_id);
        // An approved cancellation pays the provider for served calls, so it is
        // a settlement of that service and belongs in the cumulative totals —
        // otherwise `service_stats` would under-report revenue that left
        // escrow. Revocation, which pays the provider nothing, stays out.
        storage::record_settlement(&env, lease.service_id, verified_calls, payout)?;
        storage::record_provider_settlement(&env, &provider, verified_calls, payout)?;

        let token_addr = storage::get_token(&env).ok_or(Error::TokenNotSet)?;
        let contract = env.current_contract_address();
        if payout > 0 {
            transfer_exact(&env, &token_addr, &contract, &provider, &payout)?;
        }
        if refund > 0 {
            transfer_exact(&env, &token_addr, &contract, &lease.consumer, &refund)?;
        }

        LeaseCancelled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider,
            consumer: lease.consumer,
            verified_calls,
            payout,
            refund,
        }
        .publish(&env);

        Ok(())
    }

    /// Grant service access to one presenter, or pass None to revoke access.
    pub fn set_usage_delegate(
        env: Env,
        consumer: Address,
        lease_id: u64,
        delegate: Option<Address>,
    ) -> Result<(), Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;
        let lease = storage::get_lease(&env, lease_id)?;
        if lease.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        if delegate.is_some() {
            if lease.settled {
                return Err(Error::LeaseAlreadySettled);
            }
            if env.ledger().timestamp() >= lease.expires_at {
                return Err(Error::LeaseExpired);
            }
        }
        change_delegate(&env, &lease, delegate);
        Ok(())
    }

    /// Read the authorized presenter of a usable lease without extending TTL.
    pub fn get_usage_delegate(env: Env, lease_id: u64) -> Result<Option<Address>, Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        if remaining_calls_for(&lease, env.ledger().timestamp()) == 0 {
            return Ok(None);
        }
        Ok(storage::usage_delegate(&env, lease_id))
    }

    /// Propose a two-step lease transfer and return the ledger timestamp at
    /// which the proposal expires. Requires the current consumer's auth.
    ///
    /// This is the safe first half of moving a lease; nothing changes until
    /// `new_consumer` calls [`KeyLeaseRegistry::accept_lease_transfer`] before
    /// `expires_at` (`now + LEASE_TRANSFER_WINDOW_SECS`). A mistyped address
    /// therefore never receives the access right or the refund path. The lease
    /// stays owned and usable by the current consumer until acceptance.
    ///
    /// A new proposal replaces any previous one for the lease and restarts the
    /// window. Settlement, early-cancellation approval, a direct
    /// [`KeyLeaseRegistry::transfer_lease`], or a cancellation clears the
    /// pending proposal. Revocation marks the lease settled and leaves the
    /// proposal inert: `accept_lease_transfer` rejects it with
    /// `LeaseNotTransferable`, and the current consumer can still cancel it.
    ///
    /// - **Auth:** `consumer`, which must be the lease's current consumer.
    /// - **Preconditions:** the lease exists, is unsettled, and `new_consumer`
    ///   differs from the current consumer.
    /// - **Events:** `lease_transfer_proposed`.
    /// - **Errors:** `LeaseNotFound`, `Unauthorized`, `LeaseNotTransferable`,
    ///   `InvalidConsumer`, `Overflow`, `SchemaMigrationRequired`,
    ///   `SchemaVersionUnsupported`.
    pub fn propose_lease_transfer(
        env: Env,
        consumer: Address,
        lease_id: u64,
        new_consumer: Address,
    ) -> Result<u64, Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;
        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }

        let lease = storage::get_lease(&env, lease_id)?;
        if lease.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        if lease.settled {
            return Err(Error::LeaseNotTransferable);
        }
        if lease.consumer == new_consumer {
            return Err(Error::InvalidConsumer);
        }

        let now = env.ledger().timestamp();
        let expires_at = now
            .checked_add(LEASE_TRANSFER_WINDOW_SECS)
            .ok_or(Error::Overflow)?;
        storage::set_pending_lease_transfer(
            &env,
            &PendingLeaseTransfer {
                lease_id,
                from: consumer.clone(),
                new_consumer: new_consumer.clone(),
                proposed_at: now,
                expires_at,
            },
        );
        LeaseTransferProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: consumer,
            to: new_consumer,
            expires_at,
        }
        .publish(&env);
        Ok(expires_at)
    }

    /// Withdraw the pending lease transfer for `lease_id`. Requires the current
    /// consumer's auth.
    ///
    /// Works whether or not the proposal has expired, so a stale proposal can
    /// always be cleared explicitly. The lease itself is unchanged.
    ///
    /// - **Auth:** `consumer`, which must be the lease's current consumer.
    /// - **Preconditions:** a transfer proposal is pending for the lease.
    /// - **Events:** `lease_transfer_canceled`.
    /// - **Errors:** `LeaseNotFound`, `Unauthorized`, `NoPendingLeaseTransfer`,
    ///   `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
    pub fn cancel_lease_transfer(env: Env, consumer: Address, lease_id: u64) -> Result<(), Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        if lease.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        let pending = storage::get_pending_lease_transfer(&env, lease_id)
            .ok_or(Error::NoPendingLeaseTransfer)?;
        storage::remove_pending_lease_transfer(&env, lease_id);
        LeaseTransferCanceled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: consumer,
            to: pending.new_consumer,
        }
        .publish(&env);
        Ok(())
    }

    /// Accept a pending lease transfer and become the lease's consumer.
    ///
    /// The second half of the hand-over started by
    /// [`KeyLeaseRegistry::propose_lease_transfer`]. Only the proposed recipient
    /// can accept, and only before `expires_at`; the outgoing consumer's
    /// signature alone can never move the lease, and the recipient's alone can
    /// never claim it without a live proposal.
    ///
    /// - **Auth:** `new_consumer`, which must be the proposed recipient.
    /// - **Preconditions:** a proposal is pending, it names `new_consumer` and
    ///   the current consumer as proposer, the lease is unsettled, and
    ///   `now < expires_at`.
    /// - **Effects:** stores `new_consumer` as the lease owner, clears the
    ///   proposal, any pending early-cancellation request, and any usage
    ///   delegate, then extends the lease TTL by saving it.
    /// - **Events:** `lease_transfer_accepted` (and `usage_delegate_changed` if
    ///   a delegate was cleared).
    /// - **Errors:** `LeaseNotFound`, `NoPendingLeaseTransfer`, `Unauthorized`,
    ///   `LeaseNotTransferable`, `LeaseTransferExpired`, `SchemaMigrationRequired`,
    ///   `SchemaVersionUnsupported`.
    pub fn accept_lease_transfer(
        env: Env,
        new_consumer: Address,
        lease_id: u64,
    ) -> Result<(), Error> {
        new_consumer.require_auth();
        storage::check_schema(&env)?;
        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }

        let mut lease = storage::get_lease(&env, lease_id)?;
        let pending = storage::get_pending_lease_transfer(&env, lease_id)
            .ok_or(Error::NoPendingLeaseTransfer)?;

        // Only the named recipient may accept, and only a proposal made by the
        // consumer still on the lease counts.
        if pending.new_consumer != new_consumer || pending.from != lease.consumer {
            return Err(Error::Unauthorized);
        }
        if lease.settled {
            return Err(Error::LeaseNotTransferable);
        }
        if env.ledger().timestamp() >= pending.expires_at {
            return Err(Error::LeaseTransferExpired);
        }
        if lease.consumer == new_consumer {
            return Err(Error::InvalidConsumer);
        }

        if storage::usage_delegate(&env, lease_id).is_some() {
            change_delegate(&env, &lease, None);
        }
        let previous = lease.consumer.clone();
        lease.consumer = new_consumer.clone();
        storage::save_lease(&env, &lease);
        storage::move_open_lease(&env, lease.service_id, &previous, &new_consumer);
        storage::remove_cancel_request(&env, lease.lease_id);
        storage::remove_pending_lease_transfer(&env, lease_id);

        LeaseTransferAccepted {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: previous,
            to: new_consumer,
        }
        .publish(&env);

        Ok(())
    }

    /// Transfer a lease directly to a new consumer in one step, moving the
    /// access right and the refund path together. Requires the current
    /// consumer's auth.
    ///
    /// This is the immediate alternative to the two-step
    /// [`KeyLeaseRegistry::propose_lease_transfer`] /
    /// [`KeyLeaseRegistry::accept_lease_transfer`] flow: the new consumer does
    /// not have to accept it, so a mistyped address permanently receives the
    /// lease. Prefer the propose-and-accept flow; use this entry point only when
    /// the recipient is already verified and an immediate move is required.
    /// A direct transfer clears any pending transfer proposal for the lease.
    ///
    /// Because the provider and every settlement path read `lease.consumer`, a
    /// later settlement refunds `new_consumer` and the old consumer loses both
    /// the access right and any claim on the deposit.
    ///
    /// Only an unsettled, unrevoked lease can change hands. A settled lease has
    /// no rights left to transfer, and a settled lease is exactly what a
    /// proposed settlement produces, so a lease inside a challenge window cannot
    /// be moved out from under its dispute.
    pub fn transfer_lease(
        env: Env,
        consumer: Address,
        lease_id: u64,
        new_consumer: Address,
    ) -> Result<(), Error> {
        consumer.require_auth();
        storage::check_schema(&env)?;
        if storage::is_paused(&env) {
            return Err(Error::ContractPaused);
        }

        let mut lease = storage::get_lease(&env, lease_id)?;
        if lease.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        if lease.settled {
            return Err(Error::LeaseNotTransferable);
        }
        if lease.consumer == new_consumer {
            return Err(Error::InvalidConsumer);
        }

        if storage::usage_delegate(&env, lease_id).is_some() {
            change_delegate(&env, &lease, None);
        }
        let previous = lease.consumer.clone();
        lease.consumer = new_consumer.clone();
        storage::save_lease(&env, &lease);
        storage::move_open_lease(&env, lease.service_id, &previous, &new_consumer);
        storage::remove_cancel_request(&env, lease.lease_id);
        storage::remove_pending_lease_transfer(&env, lease_id);

        LeaseTransferred {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: previous,
            to: new_consumer,
        }
        .publish(&env);

        Ok(())
    }

    /// Propose a settlement and open the consumer challenge window. Requires
    /// provider auth.
    ///
    /// A lease may only be settled when it has **expired** or when
    /// `verified_calls == allocated_calls` (the consumer got everything it
    /// paid for, so there is no reason to wait). The proposal records
    /// `verified_calls * rate_per_call` as the gross amount earned, withholds
    /// the configured protocol fee from it, and records the remainder as the
    /// provider's payout plus `locked_deposit - gross earned` as the consumer's
    /// refund. It moves no funds.
    ///
    /// The fee rate and recipient are read here and locked into the proposal, so
    /// a later `set_protocol_fee` cannot change a split already under challenge.
    /// The fee never reduces the unused consumer refund, and a revoked lease pays
    /// no fee at all.
    ///
    /// The lease can no longer be settled again or revoked from this point. The
    /// payout stays locked in escrow for [`CHALLENGE_WINDOW_SECS`] (24 hours),
    /// during which the consumer may call
    /// [`crate::KeyLeaseRegistry::challenge_settlement`]. Once the window closes,
    /// anyone may call [`crate::KeyLeaseRegistry::finalize_settlement`] to release
    /// the funds. A raised challenge is decided by the admin through
    /// [`crate::KeyLeaseRegistry::resolve_challenge`]. The finalized split is
    /// added to the service's cumulative totals, which
    /// [`KeyLeaseRegistry::service_stats`] reports.
    pub fn settle_lease(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        if storage::get_service_attestor(&env, lease.service_id).is_some()
            || storage::get_service_attestors(&env, lease.service_id).is_some()
        {
            return Err(Error::AttestationRequired);
        }

        Self::_settle_lease_body(env, provider, lease, verified_calls)
    }

    /// Pay a provider for an additional, cumulative usage slice without closing
    /// the lease or its remaining allotment.
    ///
    /// `verified_calls` is cumulative for the lease and must be greater than
    /// the previously reported count. Only the newly reported calls are paid.
    pub fn settle_lease_partial(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;
        let lease = storage::get_lease(&env, lease_id)?;
        if storage::get_service_attestor(&env, lease.service_id).is_some()
            || storage::get_service_attestors(&env, lease.service_id).is_some()
        {
            return Err(Error::AttestationRequired);
        }
        Self::_settle_lease_partial_body(env, provider, lease, verified_calls)
    }

    /// Alias for `settle_lease_partial` with the same metered partial semantics.
    pub fn partial_settle_lease(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
    ) -> Result<(), Error> {
        Self::settle_lease_partial(env, provider, lease_id, verified_calls)
    }

    /// Attested cumulative partial settlement.
    ///
    /// The attestation binds the lease, service, cumulative call count and
    /// validity window. Only calls reported since the prior partial settlement
    /// are paid.
    pub fn settle_lease_partial_attested(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
        attestation: UsageAttestation,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;
        let lease = storage::get_lease(&env, lease_id)?;
        verify_attestation(&env, &lease, verified_calls, &attestation)?;
        Self::_settle_lease_partial_body(env, provider, lease, verified_calls)
    }

    /// Threshold-attested cumulative partial settlement.
    ///
    /// The attestation must meet the configured threshold for the service.
    /// Only calls reported since the prior partial settlement are paid.
    pub fn partial_settle_threshold(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
        attestation: ThresholdUsageAttestation,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;
        let lease = storage::get_lease(&env, lease_id)?;
        verify_threshold_attestation(&env, &lease, verified_calls, &attestation)?;
        Self::_settle_lease_partial_body(env, provider, lease, verified_calls)
    }

    /// Settle a lease using a signed usage attestation. Requires provider auth.
    ///
    /// The attestation must be signed by the service's registered attestor over
    /// [`usage_attestation_message`], and it must name this lease, this service
    /// and this exact `verified_calls` (`AttestationMismatch`, `AttestationStale`
    /// otherwise). Verification happens before any state changes or token
    /// transfers, so a rejected attestation costs the caller nothing but the fee.
    ///
    /// Every non-attestation rule of [`KeyLeaseRegistry::settle_lease`] still
    /// applies: the lease must be settleable, the caller must own the service,
    /// and the lease can only be settled once. A service with no attestor
    /// configured is rejected with `AttestorNotConfigured` rather than treated
    /// as attested — there would be no key to check the signature against.
    pub fn settle_lease_attested(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
        attestation: UsageAttestation,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        verify_attestation(&env, &lease, verified_calls, &attestation)?;

        Self::_settle_lease_body(env, provider, lease, verified_calls)
    }

    /// Settle a lease using an M-of-N threshold usage attestation. Requires
    /// provider auth.
    ///
    /// Requires at least `threshold` distinct valid Ed25519 signatures over
    /// [`usage_attestation_message`] from keys in the service's registered
    /// [`AttestorSet`], supplied in strictly ascending lexicographical order by
    /// `signer`. Rejects insufficient counts (`InsufficientAttestations`),
    /// duplicate signers (`DuplicateAttestorSignature`), keys outside the set
    /// (`UnknownAttestor`), and out-of-order signers (`InvalidAttestorOrder`).
    pub fn settle_lease_threshold_attested(
        env: Env,
        provider: Address,
        lease_id: u64,
        verified_calls: u32,
        attestation: ThresholdUsageAttestation,
    ) -> Result<(), Error> {
        provider.require_auth();
        storage::check_schema(&env)?;

        let lease = storage::get_lease(&env, lease_id)?;
        verify_threshold_attestation(&env, &lease, verified_calls, &attestation)?;

        Self::_settle_lease_body(env, provider, lease, verified_calls)
    }

    fn _settle_lease_partial_body(
        env: Env,
        provider: Address,
        mut lease: Lease,
        verified_calls: u32,
    ) -> Result<(), Error> {
        if lease.settled {
            return Err(Error::LeaseAlreadySettled);
        }
        if verified_calls > lease.allocated_calls {
            return Err(Error::InvalidCalls);
        }
        if verified_calls <= lease.used_calls {
            return Err(Error::InvalidCalls);
        }

        let service = storage::get_service(&env, lease.service_id)?;
        if service.provider != provider {
            return Err(Error::Unauthorized);
        }

        let mut partial =
            storage::get_partial_settlement(&env, lease.lease_id).unwrap_or_else(|| {
                let rate = lease
                    .locked_deposit
                    .checked_div(lease.allocated_calls as i128)
                    .unwrap_or(0);
                PartialSettlement {
                    paid_calls: lease.used_calls,
                    remaining_deposit: lease.locked_deposit,
                    original_rate: rate,
                }
            });

        if partial.paid_calls != lease.used_calls {
            return Err(Error::Overflow);
        }
        let delta_calls = verified_calls
            .checked_sub(partial.paid_calls)
            .ok_or(Error::Overflow)?;
        let gross = partial
            .original_rate
            .checked_mul(delta_calls as i128)
            .ok_or(Error::Overflow)?;
        if gross > partial.remaining_deposit {
            return Err(Error::Overflow);
        }
        let fee = calculate_protocol_fee(gross, storage::protocol_fee_bps(&env))?;
        let payout = gross.checked_sub(fee).ok_or(Error::Overflow)?;
        let remaining = partial
            .remaining_deposit
            .checked_sub(gross)
            .ok_or(Error::Overflow)?;

        partial.paid_calls = verified_calls;
        partial.remaining_deposit = remaining;
        lease.used_calls = verified_calls;

        storage::save_partial_settlement(&env, lease.lease_id, &partial);
        storage::save_lease(&env, &lease);
        storage::record_partial_settlement(&env, lease.service_id, &provider, delta_calls, payout)?;

        let token_addr = storage::get_token(&env).ok_or(Error::TokenNotSet)?;
        let contract = env.current_contract_address();
        if payout > 0 {
            transfer_exact(&env, &token_addr, &contract, &provider, &payout)?;
        }
        if fee > 0 {
            let recipient = storage::fee_recipient(&env).ok_or(Error::FeeRecipientNotSet)?;
            transfer_exact(&env, &token_addr, &contract, &recipient, &fee)?;
        }

        Ok(())
    }

    /// Internal helper that does the actual settlement after attestation checks.
    fn _settle_lease_body(
        env: Env,
        provider: Address,
        mut lease: Lease,
        verified_calls: u32,
    ) -> Result<(), Error> {
        let preview = settlement_split(&env, &lease, verified_calls, Some(&provider))?;
        let service = storage::get_service(&env, lease.service_id)?;
        let now = env.ledger().timestamp();
        let fully_consumed = verified_calls == lease.allocated_calls;
        if now < lease.expires_at && !fully_consumed {
            return Err(Error::LeaseNotSettleable);
        }

        // Settle at the rate the lease was created at, not the service's
        // current rate: `locked_deposit` was escrowed as
        // `original_rate * allocated_calls`, so the original rate is recovered
        // by exact division. A later `update_service` cannot change the rate
        // of an existing lease or its `locked_deposit`.
        let partial = storage::get_partial_settlement(&env, lease.lease_id);
        let (rate_per_call, remaining_deposit, prior_paid_calls) = if let Some(partial) = &partial {
            if partial.paid_calls != lease.used_calls {
                return Err(Error::Overflow);
            }
            if verified_calls < partial.paid_calls {
                return Err(Error::InvalidCalls);
            }
            (
                partial.original_rate,
                partial.remaining_deposit,
                partial.paid_calls,
            )
        } else {
            let rate = lease
                .locked_deposit
                .checked_div(lease.allocated_calls as i128)
                .ok_or(Error::Overflow)?;
            (rate, lease.locked_deposit, lease.used_calls)
        };
        let delta_calls = verified_calls
            .checked_sub(prior_paid_calls)
            .ok_or(Error::Overflow)?;
        let earned = rate_per_call
            .checked_mul(delta_calls as i128)
            .ok_or(Error::Overflow)?;
        let refund = remaining_deposit
            .checked_sub(earned)
            .ok_or(Error::Overflow)?;
        let fee_bps = storage::protocol_fee_bps(&env);
        let protocol_fee = calculate_protocol_fee(earned, fee_bps)?;
        let payout = earned.checked_sub(protocol_fee).ok_or(Error::Overflow)?;
        let (payout, refund, challengeable_until) =
            (preview.payout, preview.refund, preview.challengeable_until);
        // The recipient is resolved now, not at finalize, so the split a
        // consumer is shown during the challenge window cannot change under it.
        // `settlement_split` already rejected a nonzero fee with no recipient.
        let settlement_fee = if preview.protocol_fee > 0 {
            Some(SettlementFee {
                fee: preview.protocol_fee,
                recipient: storage::fee_recipient(&env).ok_or(Error::FeeRecipientNotSet)?,
            })
        } else {
            None
        };

        // The lease is committed to this settlement: it can no longer be settled
        // again or revoked, even though the funds stay in escrow.
        lease.used_calls = verified_calls;
        lease.settled = true;
        storage::save_lease(&env, &lease);
        storage::decrement_open_leases(&env, lease.service_id, &lease.consumer);
        // A pending early-cancellation request and pending transfer are moot
        // once the lease settles.
        storage::remove_cancel_request(&env, lease.lease_id);
        storage::remove_pending_lease_transfer(&env, lease.lease_id);

        storage::save_settlement(
            &env,
            &Settlement {
                lease_id: lease.lease_id,
                service_id: lease.service_id,
                consumer: lease.consumer.clone(),
                provider: service.provider.clone(),
                verified_calls,
                payout,
                refund,
                proposed_at: now,
                challengeable_until,
                state: SettlementState::Pending,
                challenge_evidence: BytesN::from_array(&env, &[0u8; 32]),
                challenged_at: 0,
            },
        );
        if let Some(fee) = &settlement_fee {
            storage::save_settlement_fee(&env, lease.lease_id, fee);
        }

        LeaseSettlementProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id: lease.lease_id,
            provider: service.provider,
            verified_calls,
            payout,
            refund,
            challengeable_until,
        }
        .publish(&env);

        Ok(())
    }

    /// Release a proposed settlement after its challenge window has closed.
    ///
    /// Permissionless: the provider, the consumer or any keeper can call it once
    /// `now >= challengeable_until` and no challenge is active. Funds move to
    /// the provider and consumer exactly as proposed by the provider.
    pub fn finalize_settlement(env: Env, lease_id: u64) -> Result<(), Error> {
        let (mut settlement, payout, refund, fee) = finalizable_settlement(&env, lease_id)?;
        pay_settlement(&env, &mut settlement, payout, refund, fee.as_ref())
    }

    /// Release 1 to [`MAX_FINALIZE_BATCH`] proposed settlements atomically.
    ///
    /// Permissionless, like [`KeyLeaseRegistry::finalize_settlement`]: a
    /// keeper releasing settled escrow submits one transaction for the batch
    /// instead of one per settlement. Every lease is validated first —
    /// settlement exists, still pending, unchallenged, and its challenge
    /// window closed — before any token transfer, so the batch is
    /// all-or-nothing: one invalid id rejects the whole call and no funds
    /// move. Duplicate ids are rejected with [`Error::DuplicateLeaseId`];
    /// an empty or oversized batch with [`Error::InvalidBatchSize`]. Each
    /// finalized lease emits its own `lease_settled` event, in batch order.
    pub fn finalize_settlements(env: Env, lease_ids: soroban_sdk::Vec<u64>) -> Result<(), Error> {
        if lease_ids.is_empty() || lease_ids.len() > MAX_FINALIZE_BATCH {
            return Err(Error::InvalidBatchSize);
        }

        // Validate the entire batch before the first ledger write or token
        // call, so a keeper never pays out a prefix of a bad batch.
        let mut ready = soroban_sdk::Vec::new(&env);
        let mut fees = soroban_sdk::Vec::new(&env);
        for (index, lease_id) in lease_ids.iter().enumerate() {
            if lease_ids.first_index_of(lease_id) != Some(index as u32) {
                return Err(Error::DuplicateLeaseId);
            }
            let (settlement, _, _, fee) = finalizable_settlement(&env, lease_id)?;
            ready.push_back(settlement);
            fees.push_back(fee);
        }

        for (index, mut settlement) in ready.iter().enumerate() {
            let fee = fees.get(index as u32).unwrap_or(None);
            let (payout, refund) = (settlement.payout, settlement.refund);
            pay_settlement(&env, &mut settlement, payout, refund, fee.as_ref())?;
        }
        Ok(())
    }

    /// Dispute a proposed settlement with an evidence hash. Requires consumer
    /// auth and must happen inside the challenge window.
    ///
    /// The settlement is frozen until the admin resolves the challenge; the
    /// payout cannot be finalized while it is active. A consumer may withdraw
    /// the challenge with
    /// [`crate::KeyLeaseRegistry::cancel_challenge`].
    pub fn challenge_settlement(
        env: Env,
        consumer: Address,
        lease_id: u64,
        evidence_hash: BytesN<32>,
    ) -> Result<(), Error> {
        consumer.require_auth();

        let mut settlement = storage::get_settlement(&env, lease_id)?;
        if settlement.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        match settlement.state {
            SettlementState::Finalized => return Err(Error::SettlementFinalized),
            SettlementState::Challenged => return Err(Error::SettlementChallenged),
            SettlementState::Pending => {}
        }

        let now = env.ledger().timestamp();
        if now >= settlement.challengeable_until {
            return Err(Error::ChallengeWindowClosed);
        }
        if evidence_hash == BytesN::from_array(&env, &[0u8; 32]) {
            return Err(Error::InvalidEvidence);
        }

        settlement.challenge_evidence = evidence_hash.clone();
        settlement.challenged_at = now;
        settlement.state = SettlementState::Challenged;
        storage::save_settlement(&env, &settlement);

        storage::index_challenge(&env, lease_id, true);
        LeaseChallenged {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer,
            evidence_hash,
        }
        .publish(&env);

        Ok(())
    }

    /// Withdraw an active challenge, returning the settlement to `Pending`.
    /// Requires consumer auth.
    ///
    /// Cancelling does not pay out immediately: the original challenge window
    /// still has to close before
    /// [`crate::KeyLeaseRegistry::finalize_settlement`] can release the funds.
    /// While the window remains open the consumer may challenge again.
    pub fn cancel_challenge(env: Env, consumer: Address, lease_id: u64) -> Result<(), Error> {
        consumer.require_auth();

        let mut settlement = storage::get_settlement(&env, lease_id)?;
        if settlement.consumer != consumer {
            return Err(Error::Unauthorized);
        }
        match settlement.state {
            SettlementState::Finalized => return Err(Error::SettlementFinalized),
            SettlementState::Pending => return Err(Error::NoActiveChallenge),
            SettlementState::Challenged => {}
        }

        settlement.challenge_evidence = BytesN::from_array(&env, &[0u8; 32]);
        settlement.challenged_at = 0;
        settlement.state = SettlementState::Pending;
        storage::save_settlement(&env, &settlement);

        storage::index_challenge(&env, lease_id, false);
        LeaseChallengeCancelled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer,
        }
        .publish(&env);

        Ok(())
    }

    /// Resolve an active challenge. Admin only.
    ///
    /// `upheld = true` refunds the entire deposit to the consumer and pays the
    /// provider nothing. `upheld = false` releases the proposal unchanged. The
    /// admin may resolve before or after the challenge window closes.
    pub fn resolve_challenge(
        env: Env,
        admin: Address,
        lease_id: u64,
        upheld: bool,
    ) -> Result<(), Error> {
        admin.require_auth();
        require_admin(&env, &admin)?;

        let mut settlement = storage::get_settlement(&env, lease_id)?;
        match settlement.state {
            SettlementState::Finalized => return Err(Error::SettlementFinalized),
            SettlementState::Pending => return Err(Error::NoActiveChallenge),
            SettlementState::Challenged => {}
        }

        let stored_fee = storage::get_settlement_fee(&env, lease_id);
        let (payout, refund, fee) = if upheld {
            // A upheld challenge returns the whole deposit: the withheld fee
            // belongs to the consumer in that case, not to the recipient.
            let fee_amount = stored_fee.as_ref().map_or(0, |fee| fee.fee);
            (
                0,
                settlement
                    .payout
                    .checked_add(settlement.refund)
                    .and_then(|total| total.checked_add(fee_amount))
                    .ok_or(Error::Overflow)?,
                None,
            )
        } else {
            (settlement.payout, settlement.refund, stored_fee.as_ref())
        };

        storage::index_challenge(&env, lease_id, false);
        LeaseChallengeResolved {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            admin: admin.clone(),
            upheld,
        }
        .publish(&env);

        pay_settlement(&env, &mut settlement, payout, refund, fee)
    }

    /// Reclaim the full deposit for a lease the provider never settled.
    ///
    /// The lease must be expired and at least [`SETTLE_GRACE_PERIOD_SECS`]
    /// (24 hours) must have elapsed since expiry. Requires `consumer` auth.
    /// This is the consumer's escape hatch: a provider that goes offline cannot
    /// strand escrowed funds.
    ///
    /// The lease ends as [`LeaseStatus::Revoked`], distinct from a provider
    /// settlement, and `used_calls` stays `0` because the provider earned
    /// nothing. Revocation leaves the service's revenue totals untouched.
    pub fn revoke_expired_lease(env: Env, consumer: Address, lease_id: u64) -> Result<(), Error> {
        revoke_batch(&env, consumer, soroban_sdk::vec![&env, lease_id])
    }

    /// Revoke 1 to 12 distinct expired leases and refund their owner atomically.
    pub fn revoke_expired_leases(
        env: Env,
        consumer: Address,
        lease_ids: soroban_sdk::Vec<u64>,
    ) -> Result<(), Error> {
        revoke_batch(&env, consumer, lease_ids)
    }

    // -----------------------------------------------------------------------
    // Storage maintenance
    // -----------------------------------------------------------------------

    /// Extend the storage entry of a registered service to its standard
    /// horizon. Permissionless.
    ///
    /// Reads stopped extending TTLs (a view that writes the ledger charges the
    /// caller rent and cannot run read-only), so a service that is neither
    /// created nor updated for 30 days would otherwise be evicted and start
    /// answering `ServiceNotFound` while its leases are still live. This is the
    /// explicit way to prevent that. `create_lease` bumps the service it leases
    /// from, so an actively-used service never needs this call.
    ///
    /// There is no authorisation: the caller pays for the extension out of
    /// their own transaction fee, the horizon is fixed by the storage policy
    /// rather than by the caller, and no lease or balance changes. Bumping a
    /// service you do not own is a donation of rent, not an attack.
    ///
    /// Not gated on the schema check: it changes no stored value, and keeping
    /// entries alive is exactly what a stopped registry awaiting `migrate`
    /// needs.
    pub fn bump_service(env: Env, service_id: u64) -> Result<(), Error> {
        // A miss must be an error rather than a silent no-op: `extend_ttl` on a
        // non-existent key would otherwise leave the caller paying for nothing.
        let _ = storage::get_service(&env, service_id)?;
        storage::extend_service_ttl(&env, service_id);
        Ok(())
    }

    /// Extend the storage entries of 1 to 20 distinct registered services atomically.
    pub fn bump_services(env: Env, service_ids: soroban_sdk::Vec<u64>) -> Result<(), Error> {
        if service_ids.is_empty() || service_ids.len() > MAX_BUMP_BATCH {
            return Err(Error::InvalidBatchSize);
        }
        // Validate the entire batch before extending any TTL so a duplicate or
        // unknown id fails without bumping earlier services.
        for (index, service_id) in service_ids.iter().enumerate() {
            if service_ids.first_index_of(service_id) != Some(index as u32) {
                return Err(Error::DuplicateServiceId);
            }
            let _ = storage::get_service(&env, service_id)?;
        }
        for service_id in service_ids.iter() {
            storage::extend_service_ttl(&env, service_id);
        }
        Ok(())
    }

    /// Extend the storage entry of a live lease using the existing lease TTL
    /// policy. Permissionless.
    ///
    /// A lease survives `expires_at` plus the settlement grace window plus a
    /// buffer day, and once that horizon is in the past the policy stops
    /// shrinking: it keeps asking for the grace window plus the buffer, about
    /// two days per bump, so nobody has to keep a long-lived lease alive by hand
    /// for the whole term. This call exists for the tail: a consumer who cannot
    /// get a revoke in before the horizon, or an indexer that wants the record to
    /// stay readable. It never settles, refunds, or moves a lease.
    ///
    /// # Abuse bound
    ///
    /// * The extension comes from `lease_ttl_extend` alone — the caller supplies
    ///   only a `lease_id`, so the horizon cannot be pushed past what the
    ///   lease's own `expires_at` justifies, and `extend_ttl` only ever raises
    ///   `liveUntilLedgerSeq`, never lowers it.
    /// * The rent is charged to the caller's transaction, not to the lease.
    /// * A settled lease is rejected with `LeaseAlreadySettled`: its funds have
    ///   moved, so keeping the entry alive is pure state growth, and refusing
    ///   closes the one griefing shape this call has.
    /// * No `require_auth`: nothing here is authorised on anyone's behalf.
    pub fn bump_lease(env: Env, lease_id: u64) -> Result<(), Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        if lease.settled {
            return Err(Error::LeaseAlreadySettled);
        }
        storage::extend_lease_ttl(&env, &lease);
        Ok(())
    }

    /// Permissionless bounded batch version of [`KeyLeaseRegistry::bump_lease`].
    ///
    /// Rejects empty or oversized batches (`> 20` ids) with `Error::InvalidBatchSize`
    /// and duplicate ids with `Error::DuplicateLeaseId`. Validation is all-or-nothing:
    /// any unknown or settled lease rejects the entire call before any TTL is extended.
    pub fn bump_leases(env: Env, lease_ids: Vec<u64>) -> Result<(), Error> {
        const MAX_BUMP_BATCH: u32 = 20;
        if lease_ids.is_empty() || lease_ids.len() > MAX_BUMP_BATCH {
            return Err(Error::InvalidBatchSize);
        }
        let mut seen = soroban_sdk::Vec::new(&env);
        let mut leases = soroban_sdk::Vec::new(&env);
        for lease_id in lease_ids.iter() {
            if seen.contains(lease_id) {
                return Err(Error::DuplicateLeaseId);
            }
            seen.push_back(lease_id);
            let lease = storage::get_lease(&env, lease_id)?;
            if lease.settled {
                return Err(Error::LeaseAlreadySettled);
            }
            leases.push_back(lease);
        }
        for lease in leases.iter() {
            storage::extend_lease_ttl(&env, &lease);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Read-only views
    // -----------------------------------------------------------------------

    /// Return the configured admin, or `NotInitialized` before `init`.
    pub fn get_admin(env: Env) -> Result<Address, Error> {
        storage::get_admin(&env).ok_or(Error::NotInitialized)
    }

    /// The pending admin transfer, if any. Pure read.
    ///
    /// An expired proposal is still returned (compare `expires_at` with the
    /// ledger time) until the admin cancels or replaces it; it can no longer be
    /// accepted.
    pub fn get_pending_admin(env: Env) -> Option<PendingAdminTransfer> {
        storage::get_pending_admin(&env)
    }

    /// The pending lease transfer for `lease_id`, if any. Pure read.
    ///
    /// An expired proposal is still returned (compare `expires_at` with the
    /// ledger time) until the consumer cancels or replaces it; it can no longer
    /// be accepted. Settlement, revocation or a direct transfer clears it.
    pub fn get_pending_lease_transfer(env: Env, lease_id: u64) -> Option<PendingLeaseTransfer> {
        storage::get_pending_lease_transfer(&env, lease_id)
    }

    /// Return the configured escrow token, or `TokenNotSet`.
    pub fn get_token(env: Env) -> Result<Address, Error> {
        storage::get_token(&env).ok_or(Error::TokenNotSet)
    }

    /// Return the configured protocol fee in basis points and its recipient.
    ///
    /// Older instances without fee configuration return `(0, None)`.
    pub fn get_protocol_fee(env: Env) -> (u32, Option<Address>) {
        (
            storage::protocol_fee_bps(&env),
            storage::fee_recipient(&env),
        )
    }

    /// Pending upgrade waiting out its delay, if one has been proposed.
    ///
    /// The returned `execute_after` is a ledger timestamp; clients can compare
    /// it with `ledger.timestamp()` to know when execution becomes possible.
    pub fn get_pending_upgrade(env: Env) -> Option<PendingUpgrade> {
        storage::get_pending_upgrade(&env)
    }

    /// Pending protocol fee change waiting out its delay, if one has been proposed.
    pub fn get_pending_protocol_fee(env: Env) -> Option<PendingProtocolFee> {
        storage::get_pending_protocol_fee(&env)
    }

    /// Version string embedded in the Wasm by `contractmeta!`.
    pub fn version(env: Env) -> String {
        String::from_str(&env, env!("CARGO_PKG_VERSION"))
    }

    /// Total number of services registered.
    pub fn service_count(env: Env) -> u64 {
        storage::service_count(&env)
    }

    /// Total number of leases ever created.
    pub fn lease_count(env: Env) -> u64 {
        storage::lease_count(&env)
    }

    /// Fetch a registered service. Pure read: never extends a TTL.
    pub fn get_service(env: Env, service_id: u64) -> Result<Service, Error> {
        storage::get_service(&env, service_id)
    }

    /// List the services `provider` owns, oldest first, one bounded page at a time.
    ///
    /// Reads `limit` entries from the provider's index starting at `after` and
    /// returns them with the cursor to pass back for the next page. Keep paging
    /// while `done` is `false`; `next` counts index entries consumed, not ids
    /// returned, so a page can be legitimately short when an entry no longer
    /// belongs to the provider.
    ///
    /// Ownership is re-checked against each `Service` record, which is the
    /// authority: the index is derived state that is appended to on write but
    /// pruned only on read. A provider with no index yet returns an empty page
    /// rather than an error, so a new account can page before it registers.
    ///
    /// Pure read: like every other view, it extends no TTL, its own index entry
    /// included. Use [`KeyLeaseRegistry::register_service`] or [`KeyLeaseRegistry::set_service_active`]
    /// to keep a catalogue's index alive.
    pub fn services_for_provider(
        env: Env,
        provider: Address,
        after: u32,
        limit: u32,
    ) -> Result<ProviderServicePage, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::InvalidLimit);
        }
        storage::get_provider_services(&env, &provider, after, limit)
    }

    /// List lease ids currently owned by `consumer`, in ascending creation order.
    /// Transfers are reflected immediately; the view consumes stale former-owner
    /// entries and never extends the index or lease TTLs.
    pub fn leases_for_consumer(
        env: Env,
        consumer: Address,
        after: u32,
        limit: u32,
    ) -> Result<ConsumerLeasePage, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::InvalidLimit);
        }
        storage::get_consumer_leases(&env, &consumer, after, limit)
    }

    /// Fetch a lease. Pure read: never extends a TTL.
    ///
    /// Use [`KeyLeaseRegistry::bump_lease`] to keep an entry alive.
    pub fn get_lease(env: Env, lease_id: u64) -> Result<Lease, Error> {
        storage::get_lease(&env, lease_id)
    }

    /// Fetch a lease and its derived admission state in a single read.
    ///
    /// Returns the same values as the individual views, including an optional
    /// settlement. Unlike the individual settlement lookup, this never extends
    /// any TTL. An unknown lease returns `LeaseNotFound`.
    pub fn get_lease_bundle(env: Env, lease_id: u64) -> Result<LeaseBundle, Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        let now = env.ledger().timestamp();
        let revoked = storage::is_lease_revoked(&env, &lease);
        let status = LeaseStatus::of(&lease, now, revoked);
        let remaining_calls = remaining_calls_for(&lease, now);
        let settlement = storage::peek_settlement(&env, lease_id);
        let locked_balance = locked_balance_for(&lease, settlement.as_ref())?;
        Ok(LeaseBundle {
            lease,
            status,
            remaining_calls,
            locked_balance,
            settlement: settlement.map_or(BundleSettlement::None, BundleSettlement::Some),
        })
    }

    /// Predict what [`KeyLeaseRegistry::create_lease`] would lock, without auth or a transfer.
    ///
    /// Consumers and SDKs used to re-derive the deposit and the expiry off-chain,
    /// where any change to contract semantics turns into silent drift. This view
    /// runs the same validation, in the same order, as `create_lease`, so every
    /// error it returns is the error `create_lease` would return for the same
    /// arguments — with the single exception of a balance the registry never
    /// reads: a quote says nothing about whether `consumer` can actually pay.
    ///
    /// `expires_at` is derived from the current ledger time, so a quote goes
    /// stale as soon as the ledger advances.
    pub fn quote_lease(
        env: Env,
        service_id: u64,
        requested_calls: u32,
        duration_secs: u64,
    ) -> Result<LeaseQuote, Error> {
        if requested_calls == 0 {
            return Err(Error::InvalidCalls);
        }
        if duration_secs == 0 {
            return Err(Error::InvalidDuration);
        }
        if duration_secs > MAX_LEASE_DURATION_SECS {
            return Err(Error::DurationTooLong);
        }

        let service = storage::get_service(&env, service_id)?;
        if !service.is_active {
            return Err(Error::ServiceInactive);
        }
        check_service_limits(&env, service_id, requested_calls, duration_secs)?;

        let locked_deposit = service
            .rate_per_call
            .checked_mul(requested_calls as i128)
            .ok_or(Error::Overflow)?;
        if locked_deposit <= 0 {
            return Err(Error::InvalidRate);
        }
        // Same position in create_lease's order, for the same reason: `Overflow`
        // means the product does not fit `i128`, `DepositTooLarge` means it fits
        // and is still more than one lease may lock.
        if locked_deposit > MAX_LEASE_DEPOSIT {
            return Err(Error::DepositTooLarge);
        }

        // Mirrors create_lease: a registry with no escrow token could never fund
        // the lease this quote predicts.
        if storage::get_token(&env).is_none() {
            return Err(Error::TokenNotSet);
        }

        let expires_at = env
            .ledger()
            .timestamp()
            .checked_add(duration_secs)
            .ok_or(Error::Overflow)?;

        Ok(LeaseQuote {
            locked_deposit,
            expires_at,
        })
    }

    /// Predict the split [`KeyLeaseRegistry::settle_lease`] would propose,
    /// without auth and without proposing anything. Pure read: extends no TTL.
    ///
    /// Runs the same validation and arithmetic as the settlement write path,
    /// in the same order — settled lease, call count, settleability, fee
    /// rounding and the fee-recipient check — so every error is the error a
    /// settlement attempt would return for the same arguments. The two checks
    /// a preview cannot make are the caller's: it does not require provider
    /// auth or check who is asking, and it does not enforce a service's
    /// attestation requirement, because the split an attested settlement
    /// would propose is the same split. Actually settling an attested service
    /// still needs `settle_lease_attested`.
    ///
    /// `challengeable_until` is derived from the current ledger time, so a
    /// preview goes stale as soon as the ledger advances.
    pub fn preview_settlement(
        env: Env,
        lease_id: u64,
        verified_calls: u32,
    ) -> Result<SettlementPreview, Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        settlement_split(&env, &lease, verified_calls, None)
    }

    /// Predict the split [`KeyLeaseRegistry::approve_early_cancel`] would
    /// release, without auth and without cancelling anything. Pure read:
    /// extends no TTL.
    ///
    /// A consumer considering early cancellation can read the exact payout
    /// and refund for a served-call count before requesting it, instead of
    /// reimplementing the arithmetic off chain. The same validation as the
    /// write path applies — a settled lease and an over-allotment call count
    /// are rejected with the same errors — except the checks a preview
    /// cannot make: it does not require provider auth, and it does not
    /// require a pending cancellation request, because seeing the split is
    /// what the request decision is based on.
    pub fn preview_early_cancel(
        env: Env,
        lease_id: u64,
        verified_calls: u32,
    ) -> Result<EarlyCancelPreview, Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        if lease.settled {
            return Err(Error::LeaseAlreadySettled);
        }
        early_cancel_split(&env, &lease, verified_calls)
    }

    /// Derive the lifecycle status of a lease at the current ledger time.
    /// Derive the lifecycle status of a lease at the current ledger time.
    /// Pure read.
    ///
    /// A lease whose escrow was reclaimed by the consumer reports
    /// [`LeaseStatus::Revoked`]; one the provider was paid for reports
    /// [`LeaseStatus::Settled`]. Both are final.
    pub fn lease_status(env: Env, lease_id: u64) -> Result<LeaseStatus, Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        let revoked = storage::is_lease_revoked(&env, &lease);
        Ok(LeaseStatus::of(&lease, env.ledger().timestamp(), revoked))
    }

    /// Lifetime settlement totals for a service: leases settled, calls billed
    /// and tokens paid out.
    ///
    /// Providers and indexers read revenue here instead of replaying
    /// `lease_settled` from the first ledger. Revoked leases never appear: the
    /// consumer took the deposit back and the provider earned nothing.
    ///
    /// Errors with `ServiceNotFound` for an unknown id, so a typo never reads
    /// as a service that has made nothing.
    pub fn service_stats(env: Env, service_id: u64) -> Result<ServiceStats, Error> {
        storage::get_service(&env, service_id)?;
        Ok(storage::get_service_stats(&env, service_id))
    }

    /// Lifetime settlement totals across every service owned by `provider`.
    pub fn provider_stats(env: Env, provider: Address) -> ProviderStats {
        storage::get_provider_stats(&env, &provider)
    }

    /// Paginated keeper view of pending settlements whose challenge window closed.
    pub fn settlements_ready_to_finalize(
        env: Env,
        start: u64,
        limit: u32,
    ) -> Result<SettlementPage, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::InvalidLimit);
        }
        Ok(storage::get_settlements_ready(&env, start, limit))
    }

    /// Alias with the concise `settlements_ready` name.
    pub fn settlements_ready(env: Env, start: u64, limit: u32) -> Result<SettlementPage, Error> {
        Self::settlements_ready_to_finalize(env, start, limit)
    }

    /// Storage schema the stored data conforms to. Pure read.
    ///
    /// `0` for a registry deployed before the schema was versioned. When this
    /// differs from [`KeyLeaseRegistry::code_schema_version`], state-changing calls are
    /// stopped until the admin runs [`KeyLeaseRegistry::migrate`]. `NotInitialized` before
    /// `init`.
    pub fn schema_version(env: Env) -> Result<u32, Error> {
        storage::stored_schema_version(&env).ok_or(Error::NotInitialized)
    }

    /// Storage schema the running Wasm was built for ([`SCHEMA_VERSION`]).
    /// Pure read.
    pub fn code_schema_version(_env: Env) -> u32 {
        SCHEMA_VERSION
    }

    /// Return every public timing, bound and fee constant compiled into the
    /// running Wasm.
    ///
    /// Readers use this instead of hardcoding values from documentation that
    /// can drift after an upgrade. Pure read: reads no storage and extends no
    /// TTL.
    pub fn get_protocol_constants(_env: Env) -> ProtocolConstants {
        ProtocolConstants {
            settle_grace_period_secs: SETTLE_GRACE_PERIOD_SECS,
            challenge_window_secs: CHALLENGE_WINDOW_SECS,
            upgrade_delay_secs: UPGRADE_DELAY_SECS,
            admin_transfer_window_secs: ADMIN_TRANSFER_WINDOW_SECS,
            max_lease_duration_secs: MAX_LEASE_DURATION_SECS,
            max_lease_deposit: MAX_LEASE_DEPOSIT,
            max_rate_per_call: MAX_RATE_PER_CALL,
            max_protocol_fee_bps: MAX_PROTOCOL_FEE_BPS,
            basis_points_denominator: BASIS_POINTS_DENOMINATOR,
            max_page_size: MAX_PAGE_SIZE,
            max_revoke_batch: MAX_REVOKE_BATCH,
            max_bump_batch: MAX_BUMP_BATCH,
            max_finalize_batch: MAX_FINALIZE_BATCH,
            max_attestor_set_size: MAX_ATTESTOR_SET_SIZE,
        }
    }

    /// Number of calls still available on a lease (zero once settled/expired).
    /// Number of calls still available on a lease (zero once settled/expired).
    /// Pure read.
    ///
    /// A revoked lease reports `0` like any other final lease: its allotment
    /// expired unused and the deposit is gone, so there is nothing left to
    /// authorize. The provider's earned count for a revoked lease is the
    /// `used_calls` field itself, which revocation leaves at `0`.
    pub fn remaining_calls(env: Env, lease_id: u64) -> Result<u32, Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        Ok(remaining_calls_for(&lease, env.ledger().timestamp()))
    }

    /// Fetch the settlement proposed for a lease.
    pub fn get_settlement(env: Env, lease_id: u64) -> Result<Settlement, Error> {
        storage::get_settlement(&env, lease_id)
    }

    /// Fetch the single-key settlement attestor configured for `service_id`,
    /// if any. Pure read: extends no TTL.
    pub fn get_service_attestor(env: Env, service_id: u64) -> Result<Option<BytesN<32>>, Error> {
        let _ = storage::get_service(&env, service_id)?;
        Ok(storage::get_service_attestor(&env, service_id))
    }

    /// Fetch the M-of-N threshold attestor configuration for `service_id`, if
    /// any. Pure read: extends no TTL.
    pub fn get_service_attestors(env: Env, service_id: u64) -> Option<AttestorSet> {
        storage::get_service_attestors(&env, service_id)
    }

    /// Query whether the registry is currently paused by admin emergency action.
    ///
    /// An upgraded deployment that has never called `pause` reports `false`.
    /// Total token value currently held in escrow for leases: every
    /// `locked_deposit` not yet paid out. A lease counts from creation until
    /// its funds leave escrow — approved early cancellation, revocation, or
    /// finalization / challenge resolution of its settlement. Proposing a
    /// settlement does not change it, because the funds stay in escrow during
    /// the challenge window.
    ///
    /// Leases created before this counter existed are not included; their
    /// release lowers the counter no further than zero. Read-only: it never
    /// extends a TTL.
    pub fn total_locked(env: Env) -> i128 {
        storage::total_locked(&env)
    }

    /// The configured escrow cap (`None` when uncapped) and the current
    /// [`KeyLeaseRegistry::total_locked`]. Read-only.
    pub fn get_escrow_cap(env: Env) -> (Option<i128>, i128) {
        (storage::escrow_cap(&env), storage::total_locked(&env))
    }

    /// Return whether the registry is currently paused.
    pub fn is_paused(env: Env) -> bool {
        storage::is_paused(&env)
    }

    /// Escrow balance owed to a lease, in token stroops, at the current ledger
    /// time. Includes a proposed settlement's payout and refund until it is
    /// finalized.
    pub fn locked_balance(env: Env, lease_id: u64) -> Result<i128, Error> {
        let lease = storage::get_lease(&env, lease_id)?;
        if !lease.settled {
            return Ok(lease.locked_deposit);
        }
        let settlement = storage::get_settlement(&env, lease_id).ok();
        locked_balance_for(&lease, settlement.as_ref())
    }

    /// One bounded page of the service catalogue, ascending by id.
    ///
    /// This exists so a dashboard or indexer does not have to replay the whole
    /// event history to learn what is registered. `start` is the first id to
    /// read (ids begin at 1, so `start` of 0 reads from the beginning) and
    /// `limit` is at most [`MAX_PAGE_SIZE`]. Pass `next_start` back as `start`
    /// until `done` is `true`.
    ///
    /// `done`, not the page length, is the end of the catalogue: ids whose
    /// entry has been evicted are skipped, so a short page with `done == false`
    /// just means the walk passed entries that are no longer on the ledger.
    /// [`KeyLeaseRegistry::service_count`] still counts them.
    ///
    /// Pure read: extends no TTL, including the entries it walks over.
    pub fn get_services(env: Env, start: u64, limit: u32) -> Result<ServicePage, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::InvalidLimit);
        }
        Ok(storage::services_page(&env, start, limit, false))
    }

    /// Read active services from a bounded range, passing next_start as after.
    pub fn get_active_services(env: Env, after: u64, limit: u32) -> Result<ServicePage, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::InvalidLimit);
        }
        Ok(storage::services_page(&env, after, limit, true))
    }

    /// List open challenges by ascending lease id, strictly after the cursor.
    pub fn get_challenged_leases(env: Env, after: u64, limit: u32) -> Result<ChallengePage, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::InvalidLimit);
        }
        Ok(storage::challenge_page(&env, after, limit))
    }

    /// One bounded page of the lease record, ascending by id.
    ///
    /// Same paging contract as [`KeyLeaseRegistry::get_services`]: page until `done`, and
    /// treat a short page as evicted entries rather than as the end. Lease ids
    /// are global and monotonic across services, so a page mixes services;
    /// filter by `service_id` client side.
    ///
    /// Pure read: extends no TTL. Use [`KeyLeaseRegistry::bump_lease`] to keep an entry
    /// readable.
    pub fn get_leases(env: Env, start: u64, limit: u32) -> Result<LeasePage, Error> {
        if limit == 0 || limit > MAX_PAGE_SIZE {
            return Err(Error::InvalidLimit);
        }
        Ok(storage::leases_page(&env, start, limit))
    }
}

/// Load a settlement and prove it may be finalized now: it exists, is still
/// pending, carries no active challenge, and its challenge window has
/// closed. Returns the settlement with its payout, refund and locked
/// protocol fee, moving no funds — the batch entry point validates every
/// lease through here before paying any of them.
fn finalizable_settlement(
    env: &Env,
    lease_id: u64,
) -> Result<(Settlement, i128, i128, Option<SettlementFee>), Error> {
    let settlement = storage::get_settlement(env, lease_id)?;
    match settlement.state {
        SettlementState::Finalized => return Err(Error::SettlementFinalized),
        SettlementState::Challenged => return Err(Error::SettlementChallenged),
        SettlementState::Pending => {}
    }

    if env.ledger().timestamp() < settlement.challengeable_until {
        return Err(Error::ChallengeWindowStillOpen);
    }

    let (payout, refund) = (settlement.payout, settlement.refund);
    let fee = storage::get_settlement_fee(env, lease_id);
    Ok((settlement, payout, refund, fee))
}

/// Release the funds recorded in `settlement` and mark it finalized.
///
/// checks-effects-interactions: the finalized state is persisted before any
/// token transfer, so a re-entrant token cannot release the same funds twice.
fn pay_settlement(
    env: &Env,
    settlement: &mut Settlement,
    payout: i128,
    refund: i128,
    fee: Option<&SettlementFee>,
) -> Result<(), Error> {
    let token_addr = storage::get_token(env).ok_or(Error::TokenNotSet)?;
    let protocol_fee = fee.map_or(0, |fee| fee.fee);

    // Revenue is counted once funds actually leave escrow, not when the
    // proposal is made: a challenged settlement can still be overturned.
    let paid_calls = if payout == 0 {
        0
    } else if let Some(partial) = storage::get_partial_settlement(env, settlement.lease_id) {
        settlement.verified_calls.saturating_sub(partial.paid_calls)
    } else {
        settlement.verified_calls
    };
    storage::record_settlement(env, settlement.service_id, paid_calls, payout)?;
    storage::record_provider_settlement(env, &settlement.provider, paid_calls, payout)?;

    settlement.payout = payout;
    settlement.refund = refund;
    settlement.state = SettlementState::Finalized;
    storage::save_settlement(env, settlement);

    let contract = env.current_contract_address();
    if payout > 0 {
        transfer_exact(env, &token_addr, &contract, &settlement.provider, &payout)?;
    }
    if let Some(fee) = fee {
        if fee.fee > 0 {
            transfer_exact(env, &token_addr, &contract, &fee.recipient, &fee.fee)?;
        }
    }
    if refund > 0 {
        transfer_exact(env, &token_addr, &contract, &settlement.consumer, &refund)?;
    }

    storage::remove_partial_settlement(env, settlement.lease_id);

    LeaseSettled {
        schema_version: EVENT_SCHEMA_VERSION,
        lease_id: settlement.lease_id,
        provider: settlement.provider.clone(),
        verified_calls: settlement.verified_calls,
        payout,
        protocol_fee,
        refund,
    }
    .publish(env);
    Ok(())
}

/// The settlement split for `lease` at `verified_calls`, shared by the
/// settlement write path and `preview_settlement` so the two cannot drift.
///
/// Validation runs in the write path's order. `provider` is `Some` only on
/// the write path, where ownership is checked in its original position;
/// a preview passes `None` and skips exactly that check.
fn settlement_split(
    env: &Env,
    lease: &Lease,
    verified_calls: u32,
    provider: Option<&Address>,
) -> Result<SettlementPreview, Error> {
    if lease.settled {
        return Err(Error::LeaseAlreadySettled);
    }
    if verified_calls > lease.allocated_calls {
        return Err(Error::InvalidCalls);
    }

    let service = storage::get_service(env, lease.service_id)?;
    if let Some(provider) = provider {
        if service.provider != *provider {
            return Err(Error::Unauthorized);
        }
    }

    let now = env.ledger().timestamp();
    let fully_consumed = verified_calls == lease.allocated_calls;
    if now < lease.expires_at && !fully_consumed {
        return Err(Error::LeaseNotSettleable);
    }

    // Settle at the rate the lease was created at, not the service's
    // current rate: `locked_deposit` was escrowed as
    // `original_rate * allocated_calls`, so the original rate is recovered
    // by exact division. A later `update_service` cannot change the rate
    // of an existing lease or its `locked_deposit`.
    let rate_per_call = lease
        .locked_deposit
        .checked_div(lease.allocated_calls as i128)
        .ok_or(Error::Overflow)?;
    let earned = rate_per_call
        .checked_mul(verified_calls as i128)
        .ok_or(Error::Overflow)?;
    let refund = lease
        .locked_deposit
        .checked_sub(earned)
        .ok_or(Error::Overflow)?;
    let fee_bps = storage::protocol_fee_bps(env);
    let protocol_fee = calculate_protocol_fee(earned, fee_bps)?;
    let payout = earned.checked_sub(protocol_fee).ok_or(Error::Overflow)?;
    if protocol_fee > 0 && storage::fee_recipient(env).is_none() {
        return Err(Error::FeeRecipientNotSet);
    }
    let challengeable_until = now
        .checked_add(CHALLENGE_WINDOW_SECS)
        .ok_or(Error::Overflow)?;

    Ok(SettlementPreview {
        lease_id: lease.lease_id,
        verified_calls,
        earned,
        protocol_fee,
        payout,
        refund,
        challengeable_until,
    })
}

/// The early-cancellation split for `lease` at `verified_calls`, shared by
/// `approve_early_cancel` and `preview_early_cancel` so the two cannot drift.
///
/// The caller checks the lease is unsettled (and, on the write path, that a
/// cancellation was requested) before calling, preserving the write path's
/// error order.
fn early_cancel_split(
    env: &Env,
    lease: &Lease,
    verified_calls: u32,
) -> Result<EarlyCancelPreview, Error> {
    if verified_calls > lease.allocated_calls {
        return Err(Error::InvalidCalls);
    }

    let service = storage::get_service(env, lease.service_id)?;
    let rate = service.rate_per_call;

    // Refund is the unused-call value. `verified_calls <= allocated_calls`,
    // so the subtraction cannot underflow, and the multiplication is
    // checked like every other money path. Rate is a per-call integer, so
    // no division or rounding is involved. The sum must reproduce the locked
    // deposit exactly, so a rate change since creation fails here exactly as
    // it fails the write path instead of previewing a split that could never
    // be released.
    let unused_calls = lease
        .allocated_calls
        .checked_sub(verified_calls)
        .ok_or(Error::Overflow)?;
    let payout = rate
        .checked_mul(verified_calls as i128)
        .ok_or(Error::Overflow)?;
    let refund = rate
        .checked_mul(unused_calls as i128)
        .ok_or(Error::Overflow)?;
    if payout.checked_add(refund) != Some(lease.locked_deposit) {
        return Err(Error::Overflow);
    }

    Ok(EarlyCancelPreview {
        lease_id: lease.lease_id,
        verified_calls,
        payout,
        refund,
    })
}

/// Ensure `caller` is the provider that owns the lease's service.
fn require_lease_provider(env: &Env, lease: &Lease, caller: &Address) -> Result<(), Error> {
    let service = storage::get_service(env, lease.service_id)?;
    if service.provider != *caller {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

/// Ensure `caller` matches the stored admin.
fn require_admin(env: &Env, caller: &Address) -> Result<(), Error> {
    let admin = storage::get_admin(env).ok_or(Error::NotInitialized)?;
    if admin != *caller {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

fn check_service_limits(
    env: &Env,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
) -> Result<(), Error> {
    let limits = storage::get_service_limits(env, service_id);
    if limits.max_calls > 0 && requested_calls > limits.max_calls {
        return Err(Error::ServiceLimitExceeded);
    }
    if limits.max_duration_secs > 0 && duration_secs > limits.max_duration_secs {
        return Err(Error::ServiceLimitExceeded);
    }
    Ok(())
}

/// Fund the escrow and record the lease, shared by `create_lease` and
/// `create_lease_for`.
///
/// Authorization is the callers' job: this helper runs only after the consumer
/// has signed, because the deposit is withdrawn from `consumer` and `consumer`
/// is who owns the refund path afterwards.
fn mint_lease(
    env: &Env,
    consumer: &Address,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
    reference_hash: BytesN<32>,
) -> Result<u64, Error> {
    // Both lease-creation entry points funnel through here, so a pause cannot
    // be bypassed by the delegated `create_lease_for` path.
    if storage::is_paused(env) {
        return Err(Error::ContractPaused);
    }
    if requested_calls == 0 {
        return Err(Error::InvalidCalls);
    }
    if duration_secs == 0 {
        return Err(Error::InvalidDuration);
    }
    if duration_secs > MAX_LEASE_DURATION_SECS {
        return Err(Error::DurationTooLong);
    }

    let service = storage::get_service(env, service_id)?;
    if storage::is_service_retired(env, service_id) {
        return Err(Error::ServiceRetired);
    }
    if !service.is_active {
        return Err(Error::ServiceInactive);
    }
    check_service_limits(env, service_id, requested_calls, duration_secs)?;
    if let Some(max_open) = storage::get_service_open_lease_limit(env, service_id) {
        if storage::open_lease_count(env, service_id, consumer) >= max_open {
            return Err(Error::OpenLeaseLimitExceeded);
        }
    }

    // Escrow math is checked: an overflowing deposit must never be
    // silently truncated into a cheaper lease.
    let required_deposit = service
        .rate_per_call
        .checked_mul(requested_calls as i128)
        .ok_or(Error::Overflow)?;
    if required_deposit <= 0 {
        return Err(Error::InvalidRate);
    }
    // Bound the escrow before any state or token interaction. This runs
    // after the checked multiplication on purpose: `Overflow` means the
    // product does not fit `i128`, `DepositTooLarge` means it fits and is
    // still more than a lease is allowed to lock.
    if required_deposit > MAX_LEASE_DEPOSIT {
        return Err(Error::DepositTooLarge);
    }

    // A lease with no token configured can never be funded or settled, so
    // fail before mutating state.
    let token_addr = storage::get_token(env).ok_or(Error::TokenNotSet)?;

    // The escrow cap is checked before any state write or token call.
    let new_total = storage::total_locked(env)
        .checked_add(required_deposit)
        .ok_or(Error::Overflow)?;
    if storage::escrow_cap(env).is_some_and(|cap| new_total > cap) {
        return Err(Error::EscrowCapExceeded);
    }

    let now = env.ledger().timestamp();
    let expires_at = now.checked_add(duration_secs).ok_or(Error::Overflow)?;

    let lease_id = storage::next_lease_id(env)?;
    let lease = Lease {
        lease_id,
        service_id,
        consumer: consumer.clone(),
        allocated_calls: requested_calls,
        used_calls: 0,
        expires_at,
        locked_deposit: required_deposit,
        settled: false,
        created_at: now,
        reference_hash: reference_hash.clone(),
    };

    // checks-effects-interactions: the lease exists before the token is
    // called, and the whole transaction reverts if the transfer does.
    storage::save_lease(env, &lease);
    storage::increment_open_leases(env, service_id, consumer)?;
    storage::set_total_locked(env, new_total);
    storage::extend_instance_ttl(env);
    // `get_service` above is a pure read, so an actively-leased service is
    // kept alive by the lease that consumes it.
    storage::extend_service_ttl(env, service_id);
    transfer_exact(
        env,
        &token_addr,
        consumer,
        &env.current_contract_address(),
        &required_deposit,
    )?;

    LeaseCreated {
        lease_id,
        schema_version: EVENT_SCHEMA_VERSION,
        service_id,
        consumer: consumer.clone(),
        allocated_calls: requested_calls,
        expires_at,
        locked_deposit: required_deposit,
        rate_per_call: service.rate_per_call,
        reference_hash,
    }
    .publish(env);

    Ok(lease_id)
}

/// Verify that a usage attestation is valid for the given lease.
///
/// Checks that the attestation's `valid_until` has not passed, that it
/// names the correct lease and service, and that the structure matches.
fn verify_attestation(
    env: &Env,
    lease: &Lease,
    verified_calls: u32,
    attestation: &UsageAttestation,
) -> Result<(), Error> {
    // Check that the attestation is not stale and not valid too far ahead.
    let now = env.ledger().timestamp();
    if now > attestation.valid_until {
        return Err(Error::AttestationStale);
    }
    if attestation.valid_until > now.saturating_add(MAX_ATTESTATION_VALIDITY_SECS) {
        return Err(Error::AttestationValidityTooLong);
    }

    // Check that the attestation names the correct lease and service.
    if attestation.lease_id != lease.lease_id {
        return Err(Error::AttestationMismatch);
    }
    if attestation.service_id != lease.service_id {
        return Err(Error::AttestationMismatch);
    }

    // Check that the attestation reports the exact call count.
    if attestation.verified_calls != verified_calls {
        return Err(Error::AttestationMismatch);
    }

    // Check that the service has a single attestor configured.
    let attestor = match storage::get_service_attestor(env, lease.service_id) {
        Some(attestor) => attestor,
        None => {
            if storage::get_service_attestors(env, lease.service_id).is_some() {
                return Err(Error::AttestationRequired);
            }
            return Err(Error::AttestorNotConfigured);
        }
    };

    // Bind the structural checks above to the configured public key. The host
    // crypto primitive aborts the invocation when the signature is invalid,
    // before settlement writes or token transfers are reached.
    let message = usage_attestation_message(
        env,
        &env.current_contract_address(),
        attestation.lease_id,
        attestation.service_id,
        attestation.verified_calls,
        attestation.valid_until,
    );
    env.crypto()
        .ed25519_verify(&attestor, &message, &attestation.signature);

    Ok(())
}

/// Validate an M-of-N [`AttestorSet`] configuration.
fn validate_attestor_set(config: &AttestorSet) -> Result<(), Error> {
    let len = config.attestors.len();
    if len == 0 || len > MAX_ATTESTOR_SET_SIZE {
        return Err(Error::InvalidAttestorConfig);
    }
    if config.threshold == 0 || config.threshold > len {
        return Err(Error::InvalidAttestorConfig);
    }
    for i in 0..len {
        let ki = config
            .attestors
            .get(i)
            .ok_or(Error::InvalidAttestorConfig)?
            .to_array();
        for j in (i + 1)..len {
            let kj = config
                .attestors
                .get(j)
                .ok_or(Error::InvalidAttestorConfig)?
                .to_array();
            if ki == kj {
                return Err(Error::InvalidAttestorConfig);
            }
        }
    }
    Ok(())
}

/// Return `true` if `target` is present in `attestors`.
fn contains_attestor(attestors: &soroban_sdk::Vec<BytesN<32>>, target: &[u8; 32]) -> bool {
    let len = attestors.len();
    for i in 0..len {
        if let Some(key) = attestors.get(i) {
            if &key.to_array() == target {
                return true;
            }
        }
    }
    false
}

/// Verify an M-of-N [`ThresholdUsageAttestation`] for `lease` and `verified_calls`.
fn verify_threshold_attestation(
    env: &Env,
    lease: &Lease,
    verified_calls: u32,
    attestation: &ThresholdUsageAttestation,
) -> Result<(), Error> {
    let now = env.ledger().timestamp();
    if now > attestation.valid_until {
        return Err(Error::AttestationStale);
    }
    if attestation.valid_until > now.saturating_add(MAX_ATTESTATION_VALIDITY_SECS) {
        return Err(Error::AttestationValidityTooLong);
    }
    if attestation.lease_id != lease.lease_id {
        return Err(Error::AttestationMismatch);
    }
    if attestation.service_id != lease.service_id {
        return Err(Error::AttestationMismatch);
    }
    if attestation.verified_calls != verified_calls {
        return Err(Error::AttestationMismatch);
    }

    let config = storage::get_service_attestors(env, lease.service_id)
        .ok_or(Error::AttestorNotConfigured)?;

    let sig_count = attestation.signatures.len();
    if sig_count > MAX_ATTESTOR_SET_SIZE {
        return Err(Error::InvalidAttestorConfig);
    }

    // Reject duplicate signers before checking count or ordering so repeated keys
    // (including non-adjacent ones) consistently fail with DuplicateAttestorSignature.
    for i in 0..sig_count {
        let si = attestation
            .signatures
            .get(i)
            .ok_or(Error::InvalidAttestorConfig)?;
        let ki = si.signer.to_array();
        for j in (i + 1)..sig_count {
            let sj = attestation
                .signatures
                .get(j)
                .ok_or(Error::InvalidAttestorConfig)?;
            if ki == sj.signer.to_array() {
                return Err(Error::DuplicateAttestorSignature);
            }
        }
    }

    if sig_count < config.threshold {
        return Err(Error::InsufficientAttestations);
    }

    let mut prev_signer: Option<[u8; 32]> = None;
    for i in 0..sig_count {
        let entry = attestation
            .signatures
            .get(i)
            .ok_or(Error::InvalidAttestorConfig)?;
        let signer_bytes = entry.signer.to_array();
        if !contains_attestor(&config.attestors, &signer_bytes) {
            return Err(Error::UnknownAttestor);
        }
        if let Some(prev) = prev_signer {
            if signer_bytes <= prev {
                return Err(Error::InvalidAttestorOrder);
            }
        }
        prev_signer = Some(signer_bytes);
    }

    let message = usage_attestation_message(
        env,
        &env.current_contract_address(),
        attestation.lease_id,
        attestation.service_id,
        attestation.verified_calls,
        attestation.valid_until,
    );
    for i in 0..sig_count {
        let entry = attestation
            .signatures
            .get(i)
            .ok_or(Error::InvalidAttestorConfig)?;
        env.crypto()
            .ed25519_verify(&entry.signer, &message, &entry.signature);
    }

    Ok(())
}

/// Move exactly `amount` according to both token balance views.
///
/// The registry refuses fee-on-transfer and rebasing behavior by measuring the
/// sender and recipient balances before and after the transfer and requiring an
/// exact debit and credit. A mismatch returns [`Error::InvalidTokenBehavior`],
/// which rolls back the token call and every registry write in the transaction.
fn transfer_exact(
    env: &Env,
    token_addr: &Address,
    from: &Address,
    to: &Address,
    amount: &i128,
) -> Result<(), Error> {
    if *amount <= 0 || from == to {
        return Err(Error::InvalidTokenBehavior);
    }

    let client = token::Client::new(env, token_addr);
    let from_before = client.balance(from);
    let to_before = client.balance(to);
    client.transfer(from, to, amount);
    let expected_from = from_before
        .checked_sub(*amount)
        .ok_or(Error::InvalidTokenBehavior)?;
    let expected_to = to_before.checked_add(*amount).ok_or(Error::Overflow)?;

    if client.balance(from) != expected_from || client.balance(to) != expected_to {
        return Err(Error::InvalidTokenBehavior);
    }
    Ok(())
}

fn change_delegate(env: &Env, lease: &Lease, delegate: Option<Address>) {
    storage::save_usage_delegate(env, lease, delegate.as_ref());
    UsageDelegateChanged {
        schema_version: EVENT_SCHEMA_VERSION,
        lease_id: lease.lease_id,
        consumer: lease.consumer.clone(),
        delegate,
    }
    .publish(env);
}

fn refundable_lease(env: &Env, consumer: &Address, lease_id: u64) -> Result<Lease, Error> {
    let lease = storage::get_lease(env, lease_id)?;
    if lease.consumer != *consumer {
        return Err(Error::Unauthorized);
    }
    if lease.settled {
        return Err(Error::LeaseAlreadySettled);
    }

    let now = env.ledger().timestamp();
    if now < lease.expires_at {
        return Err(Error::LeaseNotExpired);
    }

    let revoke_at = lease
        .expires_at
        .checked_add(SETTLE_GRACE_PERIOD_SECS)
        .ok_or(Error::Overflow)?;
    if now < revoke_at {
        return Err(Error::RevokeWindowNotElapsed);
    }

    Ok(lease)
}

fn revoke_batch(env: &Env, consumer: Address, ids: soroban_sdk::Vec<u64>) -> Result<(), Error> {
    consumer.require_auth();
    storage::check_schema(env)?;
    if ids.is_empty() || ids.len() > MAX_REVOKE_BATCH {
        return Err(Error::InvalidBatchSize);
    }

    // Validate the entire request before the first ledger write or token call.
    let mut leases = soroban_sdk::Vec::new(env);
    let mut total = 0i128;
    for (index, id) in ids.iter().enumerate() {
        if ids.first_index_of(id) != Some(index as u32) {
            return Err(Error::DuplicateLeaseId);
        }
        let lease = refundable_lease(env, &consumer, id)?;
        total = total
            .checked_add(lease.locked_deposit)
            .ok_or(Error::Overflow)?;
        leases.push_back(lease);
    }

    // Close every lease before interacting with the token, even for a batch.
    for mut lease in leases.iter() {
        lease.settled = true;
        storage::save_lease(env, &lease);
        storage::decrement_open_leases(env, lease.service_id, &lease.consumer);
        storage::mark_lease_revoked(env, &lease);
        storage::remove_cancel_request(env, lease.lease_id);
        // A pending lease transfer is not removed here: the batch footprint
        // is budgeted to the ledger-write limit, and an extra key per lease
        // would exceed it. `accept_lease_transfer` rejects a settled lease
        // with `LeaseNotTransferable`, so the stale proposal is inert until the
        // consumer cancels or replaces it.
    }
    storage::release_locked(env, total)?;
    if total > 0 {
        let token = storage::get_token(env).ok_or(Error::TokenNotSet)?;
        transfer_exact(
            env,
            &token,
            &env.current_contract_address(),
            &consumer,
            &total,
        )?;
    }
    for lease in leases.iter() {
        LeaseRevoked {
            lease_id: lease.lease_id,
            schema_version: EVENT_SCHEMA_VERSION,
            consumer: consumer.clone(),
            refund: lease.locked_deposit,
        }
        .publish(env);
    }
    Ok(())
}

/// Compute the remaining allotment from an already-read lease.
fn remaining_calls_for(lease: &Lease, now: u64) -> u32 {
    if lease.settled || now >= lease.expires_at {
        return 0;
    }
    lease.allocated_calls.saturating_sub(lease.used_calls)
}

/// Derive the locked balance without accessing storage.
fn locked_balance_for(lease: &Lease, settlement: Option<&Settlement>) -> Result<i128, Error> {
    if !lease.settled {
        return Ok(lease.locked_deposit);
    }
    match settlement {
        Some(settlement) if settlement.state != SettlementState::Finalized => settlement
            .payout
            .checked_add(settlement.refund)
            .ok_or(Error::Overflow),
        // Revoked leases never have a settlement, and finalized ones hold nothing.
        _ => Ok(0),
    }
}

/// Calculate a basis-point fee with floor rounding and no overflowing
/// intermediate product.
///
/// `earned` is split into its whole and fractional thousands of the denominator
/// before multiplying by `fee_bps`, so a value near `i128::MAX` cannot overflow
/// even at the 10% cap. Rounding down keeps the fee from exceeding the
/// documented share and leaves the remainder with the provider.
fn calculate_protocol_fee(earned: i128, fee_bps: u32) -> Result<i128, Error> {
    if fee_bps > MAX_PROTOCOL_FEE_BPS {
        return Err(Error::FeeTooHigh);
    }
    if earned < 0 {
        return Err(Error::Overflow);
    }

    let denominator = BASIS_POINTS_DENOMINATOR as i128;
    let fee_bps = fee_bps as i128;
    let whole = (earned / denominator)
        .checked_mul(fee_bps)
        .ok_or(Error::Overflow)?;
    let fractional = (earned % denominator)
        .checked_mul(fee_bps)
        .ok_or(Error::Overflow)?
        .checked_div(denominator)
        .ok_or(Error::Overflow)?;
    whole.checked_add(fractional).ok_or(Error::Overflow)
}
