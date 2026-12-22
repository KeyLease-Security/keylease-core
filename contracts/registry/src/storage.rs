//! Persistent storage layout and the TTL policy that guards it.
//!
//! # Who extends a TTL
//!
//! An extension moves the entry's `liveUntilLedgerSeq`, which the host books as
//! a rent bump and bills the caller for across the whole extended horizon. In
//! this package's tests that is 48,684 of the 48,798 stroops `bump_lease`
//! estimates, against 113 for the same call with the bump removed (see
//! `contracts/registry/src/test.rs`), which is why nothing on the read-only path
//! extends anything.
//! Only the calls below write, and only these calls extend a TTL:
//!
//! | Call | Instance | Service entry | Lease entry |
//! | --- | --- | --- | --- |
//! | `init`, `upgrade`, `register_service` | extend | — | — |
//! | `pause`, `unpause` | extend | — | — |
//! | `migrate` (when it migrates) | extend | — | — |
//! | `propose_admin`, `cancel_admin_transfer`, `accept_admin` | extend | — | — |
//! | `propose_lease_transfer` | — | — | pending transfer entry extends |
//! | `cancel_lease_transfer`, `accept_lease_transfer` | — | — | extend on accept (save), pending entry removed |
//! | `set_token` | extend, unless the token is unchanged | — | — |
//! | `set_service_active`, `update_service` | — | extend (save) | — |
//! | `set_service_attestor` | — | attestor entry extends when set, is removed when cleared | — |
//! | `set_service_attestors` | — | threshold attestor entry extends when set, is removed when cleared | — |
//! | `set_service_limits` | — | limits entry extends when set, is removed when cleared | — |
//! | `create_lease` | extend | extend | extend (save) |
//! | `settle_lease`, `revoke_expired_lease` | — | — | extend (save) |
//! | [`crate::KeyLeaseRegistry::bump_service`], [`crate::KeyLeaseRegistry::bump_services`] | — | extend | — |
//! | [`crate::KeyLeaseRegistry::bump_lease`] | — | — | extend |
//! | `get_pending_admin`, `get_service`, `get_lease`, `lease_status`, `remaining_calls`, `locked_balance`, `services_for_provider` | — | — | — |
//! | [`crate::KeyLeaseRegistry::get_services`], [`crate::KeyLeaseRegistry::get_leases`] | — | — | — |
//!
//! The last row is the read-only surface: it never extends anything, so a
//! simulation of it costs instructions and no rent. A lease or service that is
//! merely *read* for months has to be bumped explicitly, which is what the two
//! `bump_*` entry points are for.
//!
//! `ProviderServices(address)`, the service-id index behind
//! [`crate::KeyLeaseRegistry::services_for_provider`], follows the service rule
//! rather than the lease one: [`save_service`] extends it beside the record it
//! indexes, so any write to any of a provider's services keeps that provider's
//! catalogue alive, and no read extends it.
//!
//! # Schema version
//!
//! [`SCHEMA_VERSION`] names the `DataKey` layout and stored value shapes this
//! Wasm reads and writes. `init` stamps it into instance storage, and every
//! state-changing entry point refuses to run unless the stamp matches (see
//! [`check_schema`]). After an upgrade to a Wasm with a newer schema the
//! registry is therefore *stopped* until the admin runs `migrate`; an upgrade
//! to an older schema (a downgrade) stays stopped until it is rolled back.
//! `docs/deployment.md` documents how a migration is proposed, reviewed and
//! executed.

use soroban_sdk::{contracttype, Address, BytesN, Env, Map, Symbol, TryFromVal, Val, Vec};

/// Storage schema this Wasm reads and writes.
///
/// Bump it in the same change that alters a `DataKey` variant, a stored value
/// shape or the meaning of a stored value, and add the matching step to
/// `storage::migrate_step`. Even additive keys need a bump when older code
/// could mis-handle state written using the new layout.
///
/// | Version | Layout |
/// | --- | --- |
/// | `0` | v0.2.x and earlier: the v1 layout without a `SchemaVersion` entry |
/// | `1` | `Admin`, `Token`, `ServiceCount`, `LeaseCount`, `Service(u64)`, `Lease(u64)`, `ServiceStats(u64)`, `LeaseRevoked(u64)`, `ServiceAttestor(u64)`, `PendingUpgrade`, `ProviderServices(Address)`, `CancelRequest(u64)`, `Settlement(u64)`, `SchemaVersion`, `PendingAdmin`, `Paused`, `ProtocolFeeBps`, `FeeRecipient`, `SettlementFee(u64)`, `ServiceAttestorSet(u64)`, `UsageDelegate(u64)`, `Challenges(u32, u64)` |
/// | `2` | Version 1 plus `PendingSettlements`, `PartialSettlement(u64)`, and `ProviderStats(Address)` |
///
/// Every key in `1` other than `SchemaVersion` that v0.2.x did not have reads
/// as absent on legacy data and defaults safely, so `0 -> 1` rewrites nothing.
/// The additive keys in version 2 also default safely when absent, so `1 -> 2`
/// needs no ledger scan or rewrite. Partial-settlement and provider totals
/// start from their zero values.
pub const SCHEMA_VERSION: u32 = 2;

/// Version reported for an initialized registry that has no `SchemaVersion`
/// entry, i.e. one deployed before the schema was versioned.
pub const LEGACY_SCHEMA_VERSION: u32 = 0;

use crate::errors::Error;
use crate::types::{
    AttestorSet, CancelRequest, Lease, LeasePage, PartialSettlement, PendingAdminTransfer,
    PendingUpgrade, ProviderServicePage, ProviderStats, Service, ServicePage, ServiceStats,
    Settlement, SettlementFee, SettlementPage,
};
use crate::SETTLE_GRACE_PERIOD_SECS;

/// Expected Stellar ledger close time, used to translate lease durations into
/// ledger counts for TTL extension.
pub const LEDGER_CLOSE_SECS: u64 = 5;

/// Ledger count below which a persistent entry is extended (~1 day @ 5s ledgers).
pub const LEDGER_BUMP_THRESHOLD: u32 = 17_280;
/// Ledger count that service and instance entries are extended to (~30 days).
pub const LEDGER_BUMP_EXTEND: u32 = 518_400;

/// The longest lifetime this contract will ever ask for an entry, in ledgers
/// (~90 days @ 5s ledgers).
///
/// Every extension in this module is clamped to this constant, and the clamp is
/// a policy bound rather than a workaround: it caps how much rent a single call
/// can create and how long a stale entry can squat in the ledger, independent of
/// whatever `expires_at` happens to say. It also matters if
/// [`crate::MAX_LEASE_DURATION_SECS`] is ever raised or a lease is migrated in by
/// an upgrade, because the lease policy below is derived from `expires_at` and
/// would otherwise grow without limit.
///
/// The value sits between the largest legitimate request and the network's
/// `maxEntryTtl` ledger setting (6,312,000 ledgers on Pubnet and Testnet). The
/// longest lease is `MAX_LEASE_DURATION_SECS` (30 days), whose policy asks for
/// its term plus the settlement grace window plus one buffer day, i.e. 552,960
/// ledgers, so a 90-day ceiling never truncates a real lease while staying well
/// below the network maximum.
///
/// Note on what the clamp is *not*: `soroban-test` does not enforce
/// `maxEntryTtl` on `extend_ttl` — it accepts an extension past the network cap,
/// including `u32::MAX`, and does not evict entries as the ledger advances. So
/// this bound cannot be demonstrated as "prevents a revert" in the test host, and
/// the tests here assert the clamped value, not a host rejection.
pub const MAX_ENTRY_TTL_LEDGERS: u32 = (90 * 24 * 60 * 60 / LEDGER_CLOSE_SECS) as u32;

/// The largest extension this deployment may ask for right now: the contract
/// ceiling, narrowed by whatever lifetime the network currently publishes.
///
/// Reading the live `max_ttl` rather than hard-coding the network cap means an
/// operator that lowers `maxEntryTtl` is respected instead of contradicted. The
/// test host accepts an over-cap extension without complaint, so the clamp that
/// tests can actually pin down is [`MAX_ENTRY_TTL_LEDGERS`]; this line is the
/// same discipline applied against a live network setting.
fn ttl_ceiling(env: &Env) -> u32 {
    MAX_ENTRY_TTL_LEDGERS.min(env.storage().max_ttl())
}

/// Storage keys for the registry.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DataKey {
    /// Protocol administrator (instance storage).
    Admin,
    /// SEP-41 escrow token used for all deposits and payouts (instance storage).
    Token,
    /// Monotonic service id counter (instance storage).
    ServiceCount,
    /// Monotonic lease id counter (instance storage).
    LeaseCount,
    /// `Service` by id (persistent storage).
    Service(u64),
    /// `Lease` by id (persistent storage).
    Lease(u64),
    /// Cumulative settlement totals by service id (persistent storage).
    ServiceStats(u64),
    /// Presence marker for a lease reclaimed by its consumer (persistent storage).
    LeaseRevoked(u64),
    /// Optional ed25519 attestor key for a service (persistent storage).
    ///
    /// Kept out of [`Service`] on purpose: `Service` is a stored struct, so a
    /// new field would change the encoding of every existing service entry. A
    /// new key is invisible until the provider opts the service in.
    ServiceAttestor(u64),
    /// Pending, time-locked Wasm upgrade (instance storage). Append-only:
    /// existing keys keep their wire encoding.
    PendingUpgrade,
    /// Service ids registered by a provider, oldest first (persistent storage).
    ///
    /// Derived state, appended to by [`save_service`]: `Service.provider` stays
    /// the authority on who owns what, and the read path re-checks every id it
    /// returns. An entry here can therefore only ever make a page shorter or
    /// contain an id the provider no longer owns — never report a service that
    /// belongs to someone else.
    ProviderServices(Address),
    /// Pending early-cancellation request by lease id (persistent storage).
    CancelRequest(u64),
    /// `Settlement` by lease id (persistent storage).
    Settlement(u64),
    /// Storage schema version this registry's data was written under
    /// (instance storage). See [`SCHEMA_VERSION`].
    SchemaVersion,
    /// Admin hand-over awaiting acceptance (instance storage).
    ///
    /// Kept in instance storage on purpose: it shares the configuration
    /// entry's TTL, which every admin call extends, and it is bounded to a
    /// single value, so it adds no new rent policy of its own.
    PendingAdmin,
    /// Emergency pause flag (instance storage). Appended so every existing
    /// `DataKey` keeps its encoding; an absent key means unpaused.
    Paused,
    /// Protocol fee in basis points (instance storage). Appended; an absent key
    /// means a zero fee.
    ProtocolFeeBps,
    /// Recipient of a non-zero protocol fee (instance storage). Appended; an
    /// absent key means no recipient.
    FeeRecipient,
    /// Protocol fee locked in for a proposed settlement (persistent storage).
    /// Appended; an absent key means the proposal carries no fee.
    SettlementFee(u64),
    /// Optional M-of-N threshold attestor set for a service (persistent storage).
    /// Appended; an absent key means no threshold set is configured.
    ServiceAttestorSet(u64),
    /// Optional presenter, stored separately to preserve legacy leases.
    UsageDelegate(u64),
    /// Persistent bitmap keyed by bit shift and aligned id prefix.
    Challenges(u32, u64),
    /// Ordered lease ids with pending settlements, used by keeper pagination.
    PendingSettlements,
    /// Calls and escrow remaining after partial settlements, keyed by lease id.
    PartialSettlement(u64),
    /// Lifetime provider settlement totals, keyed by provider address.
    ProviderStats(Address),
}

// ---------------------------------------------------------------------------
// Initialization / configuration
// ---------------------------------------------------------------------------

pub fn is_initialized(env: &Env) -> bool {
    env.storage().instance().has(&DataKey::Admin)
}

pub fn set_admin(env: &Env, admin: &Address) {
    env.storage().instance().set(&DataKey::Admin, admin);
}

pub fn get_admin(env: &Env) -> Option<Address> {
    env.storage().instance().get(&DataKey::Admin)
}

// ---------------------------------------------------------------------------
// Schema version
// ---------------------------------------------------------------------------

pub fn set_schema_version(env: &Env, version: u32) {
    env.storage()
        .instance()
        .set(&DataKey::SchemaVersion, &version);
}

pub fn has_schema_version(env: &Env) -> bool {
    env.storage().instance().has(&DataKey::SchemaVersion)
}

/// Schema the stored data conforms to: the stamped version, or
/// [`LEGACY_SCHEMA_VERSION`] for a registry initialized before stamping
/// existed. `None` for a registry that holds no configuration yet.
pub fn stored_schema_version(env: &Env) -> Option<u32> {
    match env.storage().instance().get(&DataKey::SchemaVersion) {
        Some(version) => Some(version),
        None if is_initialized(env) => Some(LEGACY_SCHEMA_VERSION),
        None => None,
    }
}

/// Fail closed unless the stored data matches the schema this Wasm was built
/// for.
///
/// A registry with no configuration has nothing to misread and passes.
/// Older data needs `migrate` first; newer data means a downgrade, which this
/// code cannot read safely and must not write over.
pub fn check_schema(env: &Env) -> Result<(), Error> {
    match stored_schema_version(env) {
        None => Ok(()),
        Some(v) if v == SCHEMA_VERSION => Ok(()),
        Some(v) if v < SCHEMA_VERSION => Err(Error::SchemaMigrationRequired),
        Some(_) => Err(Error::SchemaVersionUnsupported),
    }
}

/// Apply the migration from schema `from` to `from + 1`.
///
/// Each arm must be bounded: it may rewrite instance storage, but it must not
/// iterate over services or leases. A change to persistent entries is migrated
/// lazily, by the accessor that reads them, and the arm only records that the
/// new readers are in place. Unknown versions have no path and are rejected.
pub fn migrate_step(_env: &Env, from: u32) -> Result<(), Error> {
    match from {
        // 0 -> 1: the layout is unchanged; versioning only adds the
        // `SchemaVersion` stamp, which the caller writes after the last step.
        0 => Ok(()),
        // 1 -> 2: appended keys are optional derived state and default safely.
        1 => Ok(()),
        _ => Err(Error::SchemaVersionUnsupported),
    }
}

// ---------------------------------------------------------------------------
// Admin rotation
// ---------------------------------------------------------------------------

pub fn set_pending_admin(env: &Env, pending: &PendingAdminTransfer) {
    env.storage()
        .instance()
        .set(&DataKey::PendingAdmin, pending);
}

pub fn get_pending_admin(env: &Env) -> Option<PendingAdminTransfer> {
    env.storage().instance().get(&DataKey::PendingAdmin)
}

pub fn clear_pending_admin(env: &Env) {
    env.storage().instance().remove(&DataKey::PendingAdmin);
}

pub fn set_token(env: &Env, token: &Address) {
    env.storage().instance().set(&DataKey::Token, token);
}

pub fn get_token(env: &Env) -> Option<Address> {
    env.storage().instance().get(&DataKey::Token)
}

// ---------------------------------------------------------------------------
// Protocol fee configuration
// ---------------------------------------------------------------------------

/// Store the protocol fee in basis points (instance storage).
pub fn set_protocol_fee_bps(env: &Env, fee_bps: u32) {
    env.storage()
        .instance()
        .set(&DataKey::ProtocolFeeBps, &fee_bps);
}

/// Configured protocol fee in basis points; an absent key means zero.
pub fn protocol_fee_bps(env: &Env) -> u32 {
    env.storage()
        .instance()
        .get(&DataKey::ProtocolFeeBps)
        .unwrap_or(0)
}

/// Store the protocol fee recipient (instance storage).
pub fn set_fee_recipient(env: &Env, fee_recipient: Option<Address>) {
    env.storage()
        .instance()
        .set(&DataKey::FeeRecipient, &fee_recipient);
}

/// Configured protocol fee recipient; an absent key means no recipient.
pub fn fee_recipient(env: &Env) -> Option<Address> {
    env.storage()
        .instance()
        .get(&DataKey::FeeRecipient)
        .unwrap_or(None)
}

// ---------------------------------------------------------------------------
// Escrow totals
// ---------------------------------------------------------------------------

/// Value currently held in escrow for leases; absent means zero.
pub fn total_locked(env: &Env) -> i128 {
    env.storage()
        .instance()
        .get(&DataKey::TotalLocked)
        .unwrap_or(0)
}

pub fn set_total_locked(env: &Env, total: i128) {
    env.storage().instance().set(&DataKey::TotalLocked, &total);
}

/// Lower the escrow counter by `amount` released from escrow.
///
/// A lease created before the counter existed was never added to it, so the
/// result is floored at zero instead of failing: releasing legacy escrow must
/// never be blocked by bookkeeping.
pub fn release_locked(env: &Env, amount: i128) -> Result<(), Error> {
    let total = total_locked(env)
        .checked_sub(amount)
        .ok_or(Error::Overflow)?
        .max(0);
    set_total_locked(env, total);
    Ok(())
}

/// Configured cap on the escrow total; absent means no cap.
pub fn escrow_cap(env: &Env) -> Option<i128> {
    env.storage()
        .instance()
        .get(&DataKey::EscrowCap)
        .unwrap_or(None)
}

pub fn set_escrow_cap(env: &Env, cap: Option<i128>) {
    match cap {
        Some(cap) => env
            .storage()
            .instance()
            .set(&DataKey::EscrowCap, &Some(cap)),
        None => env.storage().instance().remove(&DataKey::EscrowCap),
    }
}

// ---------------------------------------------------------------------------
// Emergency pause
// ---------------------------------------------------------------------------

/// Whether new commitments are currently blocked by an admin emergency pause.
///
/// The key is absent on every deployment that predates this feature, so the
/// default is `false` and an upgrade needs no data migration.
pub fn is_paused(env: &Env) -> bool {
    env.storage()
        .instance()
        .get(&DataKey::Paused)
        .unwrap_or(false)
}

/// Set or clear the emergency pause flag in instance storage.
pub fn set_paused(env: &Env, paused: bool) {
    env.storage().instance().set(&DataKey::Paused, &paused);
}

/// Store a pending upgrade, replacing any previous proposal.
pub fn set_pending_upgrade(env: &Env, pending: &PendingUpgrade) {
    env.storage()
        .instance()
        .set(&DataKey::PendingUpgrade, pending);
}

/// Return the pending upgrade, if one is queued.
pub fn get_pending_upgrade(env: &Env) -> Option<PendingUpgrade> {
    env.storage().instance().get(&DataKey::PendingUpgrade)
}

/// Drop a pending upgrade after execution or cancellation.
pub fn remove_pending_upgrade(env: &Env) {
    env.storage().instance().remove(&DataKey::PendingUpgrade);
}

/// Store a pending protocol fee change, replacing any previous proposal.
pub fn set_pending_protocol_fee(env: &Env, pending: &PendingProtocolFee) {
    env.storage()
        .instance()
        .set(&DataKey::PendingProtocolFee, pending);
}

/// Return the pending protocol fee change, if any.
pub fn get_pending_protocol_fee(env: &Env) -> Option<PendingProtocolFee> {
    env.storage().instance().get(&DataKey::PendingProtocolFee)
}

/// Clear a pending protocol fee change.
pub fn remove_pending_protocol_fee(env: &Env) {
    env.storage()
        .instance()
        .remove(&DataKey::PendingProtocolFee);
}

/// Bump the TTL of the instance (configuration) storage entry.
pub fn extend_instance_ttl(env: &Env) {
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage()
        .instance()
        .extend_ttl(LEDGER_BUMP_THRESHOLD, extend_to);
}

// ---------------------------------------------------------------------------
// Monotonic identifiers
// ---------------------------------------------------------------------------

pub fn next_service_id(env: &Env) -> Result<u64, Error> {
    let next = service_count(env).checked_add(1).ok_or(Error::Overflow)?;
    env.storage().instance().set(&DataKey::ServiceCount, &next);
    Ok(next)
}

pub fn next_lease_id(env: &Env) -> Result<u64, Error> {
    let next = lease_count(env).checked_add(1).ok_or(Error::Overflow)?;
    env.storage().instance().set(&DataKey::LeaseCount, &next);
    Ok(next)
}

/// Whether changing the escrow token would affect a live or unsettled lease.
///
/// A lease is locked unless it is settled and has no pending settlement
/// record. Revoked leases are settled and therefore permitted to be excluded.
pub fn escrow_token_locked(env: &Env) -> bool {
    let count = lease_count(env);
    let mut id = 1u64;
    while id <= count {
        if let Some(lease) = env
            .storage()
            .persistent()
            .get::<DataKey, Lease>(&DataKey::Lease(id))
        {
            if !lease.settled {
                return true;
            }
            if let Some(settlement) = env
                .storage()
                .persistent()
                .get::<DataKey, Settlement>(&DataKey::Settlement(id))
            {
                if settlement.state != crate::types::SettlementState::Finalized {
                    return true;
                }
            }
        }
        id = match id.checked_add(1) {
            Some(next) => next,
            None => break,
        };
    }
    false
}

pub fn service_count(env: &Env) -> u64 {
    env.storage()
        .instance()
        .get(&DataKey::ServiceCount)
        .unwrap_or(0)
}

pub fn lease_count(env: &Env) -> u64 {
    env.storage()
        .instance()
        .get(&DataKey::LeaseCount)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Services
// ---------------------------------------------------------------------------

/// Persist a service, keep its entry alive for the standard horizon, and maintain
/// the per-provider index in the same step.
///
/// Every write path (`register_service`, `set_service_active`, `update_service`)
/// goes through here, so a service that is being maintained never needs an
/// explicit bump. This is
/// also the only write path for a `Service`, so the index cannot be forgotten by a
/// future entry point: when a service transfer rewrites the record, the id lands
/// in the new owner's index on its own. See [`index_service`].
pub fn save_service(env: &Env, service: &Service) {
    let key = DataKey::Service(service.service_id);
    env.storage().persistent().set(&key, service);
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
    index_service(env, service);
}

/// Permanently mark a service as retired. There is intentionally no clear path.
pub fn retire_service(env: &Env, service_id: u64) {
    let key = DataKey::ServiceRetired(service_id);
    env.storage().persistent().set(&key, &true);
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
}

pub fn is_service_retired(env: &Env, service_id: u64) -> bool {
    env.storage()
        .persistent()
        .get(&DataKey::ServiceRetired(service_id))
        .unwrap_or(false)
}

/// Bump a service entry's TTL without reading it back to the caller.
///
/// This is the only path that extends a service's lifetime other than saving
/// it; [`get_service`] is a pure lookup. The service's attestor entry, when it
/// has one, is carried along: a lease keeps the service it leases from alive,
/// and the attestor key decides whether a settlement needs a signature, so the
/// two must not drift apart on the same call.
pub fn extend_service_ttl(env: &Env, service_id: u64) {
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage().persistent().extend_ttl(
        &DataKey::Service(service_id),
        LEDGER_BUMP_THRESHOLD,
        extend_to,
    );

    let attestor_key = DataKey::ServiceAttestor(service_id);
    if env.storage().persistent().has(&attestor_key) {
        env.storage()
            .persistent()
            .extend_ttl(&attestor_key, LEDGER_BUMP_THRESHOLD, extend_to);
    }

    let threshold_key = DataKey::ServiceAttestorSet(service_id);
    if env.storage().persistent().has(&threshold_key) {
        env.storage()
            .persistent()
            .extend_ttl(&threshold_key, LEDGER_BUMP_THRESHOLD, extend_to);
    }

    let limits_key = DataKey::ServiceLimits(service_id);
    if env.storage().persistent().has(&limits_key) {
        env.storage()
            .persistent()
            .extend_ttl(&limits_key, LEDGER_BUMP_THRESHOLD, extend_to);
    }
    // Retired services are inactive, so only inspect the retirement marker for
    // an inactive service. This keeps the common active-service batch path
    // within Soroban's 100-entry footprint while still carrying the permanent
    // marker forward whenever its service is explicitly bumped.
    let service_is_inactive = env
        .storage()
        .persistent()
        .get::<_, Service>(&DataKey::Service(service_id))
        .is_some_and(|service| !service.is_active);
    if service_is_inactive {
        let retired_key = DataKey::ServiceRetired(service_id);
        if env.storage().persistent().has(&retired_key) {
            env.storage()
                .persistent()
                .extend_ttl(&retired_key, LEDGER_BUMP_THRESHOLD, extend_to);
        }
    }
}

/// Set or clear per-service lease limits. Storing `(0, 0)` removes the entry.
pub fn set_service_limits(env: &Env, service_id: u64, limits: &ServiceLimits) {
    let key = DataKey::ServiceLimits(service_id);
    if limits.max_calls == 0 && limits.max_duration_secs == 0 {
        env.storage().persistent().remove(&key);
    } else {
        env.storage().persistent().set(&key, limits);
        let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
        env.storage()
            .persistent()
            .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
    }
}

/// Pure lookup for a service's configured lease limits (zeros when unset).
pub fn get_service_limits(env: &Env, service_id: u64) -> ServiceLimits {
    env.storage()
        .persistent()
        .get(&DataKey::ServiceLimits(service_id))
        .unwrap_or(ServiceLimits {
            max_calls: 0,
            max_duration_secs: 0,
        })
}

/// Set or clear the per-consumer open-lease cap for a service. Passing `None`
/// removes the entry and restores the uncapped default.
pub fn set_service_open_lease_limit(env: &Env, service_id: u64, max_open_leases: Option<u32>) {
    let key = DataKey::ServiceOpenLeaseLimit(service_id);
    match max_open_leases {
        Some(limit) => {
            env.storage().persistent().set(&key, &limit);
            let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
            env.storage()
                .persistent()
                .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
        }
        None => env.storage().persistent().remove(&key),
    }
}

/// Pure lookup for a service's per-consumer open-lease cap.
pub fn get_service_open_lease_limit(env: &Env, service_id: u64) -> Option<u32> {
    env.storage()
        .persistent()
        .get(&DataKey::ServiceOpenLeaseLimit(service_id))
}

/// Count the unsettled leases `consumer` currently holds for `service_id`.
pub fn open_lease_count(env: &Env, service_id: u64, consumer: &Address) -> u32 {
    env.storage()
        .persistent()
        .get(&DataKey::ConsumerOpenLeases(service_id, consumer.clone()))
        .unwrap_or(0)
}

/// Record one more unsettled lease for `consumer` on `service_id`.
pub fn increment_open_leases(env: &Env, service_id: u64, consumer: &Address) -> Result<(), Error> {
    let key = DataKey::ConsumerOpenLeases(service_id, consumer.clone());
    let next = open_lease_count(env, service_id, consumer)
        .checked_add(1)
        .ok_or(Error::Overflow)?;
    env.storage().persistent().set(&key, &next);
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
    Ok(())
}

/// Record that one unsettled lease for `consumer` on `service_id` has closed.
pub fn decrement_open_leases(env: &Env, service_id: u64, consumer: &Address) {
    let key = DataKey::ConsumerOpenLeases(service_id, consumer.clone());
    let count = open_lease_count(env, service_id, consumer);
    if count <= 1 {
        env.storage().persistent().remove(&key);
    } else {
        env.storage().persistent().set(&key, &(count - 1));
        let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
        env.storage()
            .persistent()
            .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
    }
}

/// Move an unsettled lease's open-lease slot from one consumer to another.
pub fn move_open_lease(env: &Env, service_id: u64, from: &Address, to: &Address) {
    decrement_open_leases(env, service_id, from);
    // A transfer cannot overflow a u32 counter in practice; saturate rather
    // than fail a transfer that is otherwise valid.
    let key = DataKey::ConsumerOpenLeases(service_id, to.clone());
    let next = open_lease_count(env, service_id, to).saturating_add(1);
    env.storage().persistent().set(&key, &next);
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
}

// ---------------------------------------------------------------------------
// Optional attestor
// ---------------------------------------------------------------------------

/// Register, replace or clear the ed25519 attestor key of a service.
///
/// `None` removes both the single-attestor key and any threshold attestor set,
/// restoring the no-attestor trust model. Setting `Some` replaces any existing
/// threshold set so a service stays unambiguously in one attestation mode.
pub fn set_service_attestor(env: &Env, service_id: u64, attestor: Option<&BytesN<32>>) {
    let key = DataKey::ServiceAttestor(service_id);
    let threshold_key = DataKey::ServiceAttestorSet(service_id);
    env.storage().persistent().remove(&threshold_key);
    match attestor {
        Some(attestor) => {
            env.storage().persistent().set(&key, attestor);
            let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
            env.storage()
                .persistent()
                .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
        }
        None => env.storage().persistent().remove(&key),
    }
}

/// Pure lookup for a service's attestor key. An absent entry means the service
/// has not opted in to single-key attestation.
pub fn get_service_attestor(env: &Env, service_id: u64) -> Option<BytesN<32>> {
    env.storage()
        .persistent()
        .get(&DataKey::ServiceAttestor(service_id))
}

/// Register, replace or clear the M-of-N threshold attestor set of a service.
///
/// Setting `Some` removes any single-attestor entry so the service stays in
/// threshold mode; `None` clears the threshold set.
pub fn set_service_attestors(env: &Env, service_id: u64, config: Option<&AttestorSet>) {
    let key = DataKey::ServiceAttestorSet(service_id);
    match config {
        Some(config) => {
            env.storage()
                .persistent()
                .remove(&DataKey::ServiceAttestor(service_id));
            env.storage().persistent().set(&key, config);
            let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
            env.storage()
                .persistent()
                .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
        }
        None => env.storage().persistent().remove(&key),
    }
}

/// Pure lookup for a service's threshold attestor set.
pub fn get_service_attestors(env: &Env, service_id: u64) -> Option<AttestorSet> {
    env.storage()
        .persistent()
        .get(&DataKey::ServiceAttestorSet(service_id))
}

/// Pure lookup: reads a service and touches no storage metadata.
///
/// Reads must not extend TTL: a "view" that bumps an entry bills the caller for
/// the whole extended horizon, which is why `get_service` costs 113 stroops and
/// `bump_service` over it costs tens of thousands.
pub fn get_service(env: &Env, service_id: u64) -> Result<Service, Error> {
    env.storage()
        .persistent()
        .get(&DataKey::Service(service_id))
        .ok_or(Error::ServiceNotFound)
}

/// Read up to `limit` service entries from `start`, ascending by id.
///
/// Id spaces are monotonic from 1, and an id whose entry was evicted is
/// skipped, so `done` rather than the page length is the end marker. Looking
/// at a service extends no TTL; callers that need an entry to stay alive use
/// [`crate::KeyLeaseRegistry::bump_service`].
pub fn services_page(env: &Env, start: u64, limit: u32, active_only: bool) -> ServicePage {
    let count = service_count(env);
    let first = start.max(1);
    let end = first.saturating_add(limit as u64);
    let mut services = Vec::new(env);
    let mut next = first;

    while next < end && next <= count {
        if let Some(service) = env
            .storage()
            .persistent()
            .get::<_, Service>(&DataKey::Service(next))
        {
            if !active_only || service.is_active {
                services.push_back(service);
            }
        }
        next += 1;
    }

    ServicePage {
        services,
        next_start: next,
        done: next > count,
    }
}

/// Append `service.service_id` to its provider's index and keep that index alive.
///
/// Idempotence comes from the index itself rather than from comparing against the
/// stored record: re-registering the same service appends nothing, so
/// `save_service` can call this unconditionally. The TTL is extended on every save
/// rather than only on an append, which is what lets `set_service_active` refresh a
/// catalogue it does not add to. The index is append-only, which makes it
/// self-healing in one direction and deliberately lazy in the other — if a
/// service is later transferred, its id stays in the old owner's page and
/// [`get_provider_services`] drops it on read. Nothing here can leak a service
/// the provider does not own.
fn index_service(env: &Env, service: &Service) {
    let key = DataKey::ProviderServices(service.provider.clone());
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    if !ids.contains(service.service_id) {
        ids.push_back(service.service_id);
        env.storage().persistent().set(&key, &ids);
    }
    // Extended on every save, not only on an append: `set_service_active` rewrites a
    // record whose id is already indexed, and a provider maintaining its catalogue is
    // also keeping the index that lists it alive. By the time control reaches here the
    // entry exists — an absent index always takes the append above — so the extension
    // cannot hit the missing-key path.
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
}

/// Return up to `limit` of `provider`'s services, starting at index entry `after`.
///
/// The page is bounded by `limit` regardless of how long the index is, and the
/// only walk-in-storage cost is one read per entry consumed. This is a pure read
/// in the sense the module doc means: it extends nothing, neither the listed
/// `Service` records nor the provider's own index entry.
pub fn get_provider_services(
    env: &Env,
    provider: &Address,
    after: u32,
    limit: u32,
) -> Result<ProviderServicePage, Error> {
    let key = DataKey::ProviderServices(provider.clone());
    let Some(ids) = env.storage().persistent().get::<DataKey, Vec<u64>>(&key) else {
        // A provider that has never had an index entry — never registered, or let it
        // expire — has an empty catalogue as far as discovery is concerned. That is a
        // normal answer, not an error, and callers cannot tell the two apart.
        return Ok(ProviderServicePage {
            service_ids: Vec::new(env),
            next: 0,
            done: true,
        });
    };

    let total = ids.len();
    let mut cursor = after.min(total);
    let mut service_ids = Vec::new(env);
    let mut consumed = 0u32;
    while consumed < limit {
        let Some(service_id) = ids.get(cursor) else {
            break;
        };
        cursor += 1;
        consumed += 1;
        if indexed_service(env, provider, service_id) {
            service_ids.push_back(service_id);
        }
    }

    Ok(ProviderServicePage {
        service_ids,
        next: cursor,
        done: cursor >= total,
    })
}

/// Whether `service_id` still belongs to `provider` according to the record, the
/// single authority on ownership.
fn indexed_service(env: &Env, provider: &Address, service_id: u64) -> bool {
    env.storage()
        .persistent()
        .get::<DataKey, Service>(&DataKey::Service(service_id))
        .is_some_and(|service| service.provider == *provider)
}

// ---------------------------------------------------------------------------
// Leases
// ---------------------------------------------------------------------------
//
// `Lease` gained a `created_at` field, and a `#[contracttype]` struct decodes by
// unpacking the exact field-name keys it knows: a value written before that field
// existed cannot be decoded into the current `Lease`, and the host raises (it does
// not return an error) when the key count differs. `get_lease` therefore inspects
// the stored map first and reads the pre-`created_at` shape through `LegacyLease`,
// reporting `created_at = 0` (unknown) instead of trapping. That keeps pre-upgrade
// leases settleable and revocable, i.e. escrow stays releasable across an upgrade.
//
// The change is append-only in every other sense: no `DataKey` variant was added,
// removed or renumbered, and the new field is last in the struct. Nothing has to
// be migrated up front, and an entry is rewritten in the current shape the next
// time it is saved (settlement or revocation).

/// Number of fields in the pre-`created_at` lease encoding.
const LEGACY_LEASE_FIELDS: u32 = 8;

/// Number of fields in the lease encoding before `reference_hash` existed
/// (the pre-`created_at` fields plus `created_at`).
const PRE_REFERENCE_LEASE_FIELDS: u32 = 9;

/// The `Lease` shape stored before `reference_hash` existed. Used only to
/// decode existing entries; never written except by tests.
#[contracttype]
struct PreReferenceLease {
    lease_id: u64,
    service_id: u64,
    consumer: Address,
    allocated_calls: u32,
    used_calls: u32,
    expires_at: u64,
    locked_deposit: i128,
    settled: bool,
    created_at: u64,
}

/// The `Lease` shape stored by releases before `created_at` existed. Used only to
/// decode existing entries; never written except by tests.
#[contracttype]
struct LegacyLease {
    lease_id: u64,
    service_id: u64,
    consumer: Address,
    allocated_calls: u32,
    used_calls: u32,
    expires_at: u64,
    locked_deposit: i128,
    settled: bool,
}

/// Persist a lease and extend its entry for as long as the lease can matter.
pub fn save_lease(env: &Env, lease: &Lease) {
    let key = DataKey::Lease(lease.lease_id);
    env.storage().persistent().set(&key, lease);
    env.storage().persistent().extend_ttl(
        &key,
        LEDGER_BUMP_THRESHOLD,
        lease_ttl_extend(env, lease),
    );
    index_consumer_lease(env, lease);
}

fn index_consumer_lease(env: &Env, lease: &Lease) {
    let key = DataKey::ConsumerLeases(lease.consumer.clone());
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    if !ids.contains(lease.lease_id) {
        ids.push_back(lease.lease_id);
        env.storage().persistent().set(&key, &ids);
    }
    let extend_to = LEDGER_BUMP_EXTEND.min(ttl_ceiling(env));
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, extend_to);
}

/// Return ids the consumer currently owns without extending any TTL.
/// Transfers leave stale entries behind, which are skipped by checking each
/// lease's current consumer before returning its id.
pub fn get_consumer_leases(
    env: &Env,
    consumer: &Address,
    after: u32,
    limit: u32,
) -> Result<ConsumerLeasePage, Error> {
    let key = DataKey::ConsumerLeases(consumer.clone());
    let Some(ids) = env.storage().persistent().get::<_, Vec<u64>>(&key) else {
        return Ok(ConsumerLeasePage {
            lease_ids: Vec::new(env),
            next: 0,
            done: true,
        });
    };

    let total = ids.len();
    let mut cursor = after.min(total);
    let mut lease_ids = Vec::new(env);
    let mut consumed = 0u32;
    while consumed < limit {
        let Some(lease_id) = ids.get(cursor) else {
            break;
        };
        cursor += 1;
        consumed += 1;
        if get_lease(env, lease_id).is_ok_and(|lease| lease.consumer == *consumer) {
            lease_ids.push_back(lease_id);
        }
    }
    Ok(ConsumerLeasePage {
        lease_ids,
        next: cursor,
        done: cursor >= total,
    })
}

/// Bump a lease entry's TTL to whatever its own policy asks for.
///
/// Separated from [`get_lease`] so that keeping an entry alive is an explicit,
/// metered operation rather than a side effect of reading it. Soroban's
/// `extend_ttl` can only raise `liveUntilLedgerSeq`, so this never shortens a
/// lease that was already extended further.
pub fn extend_lease_ttl(env: &Env, lease: &Lease) {
    let key = DataKey::Lease(lease.lease_id);
    env.storage().persistent().extend_ttl(
        &key,
        LEDGER_BUMP_THRESHOLD,
        lease_ttl_extend(env, lease),
    );
}

/// Ledgers a lease entry must survive: its remaining term, the provider's
/// settlement grace window, and a one-day read buffer.
///
/// Only the time the lease can actually be acted on is paid for. Extending every
/// lease to the generic thirty-day horizon made Soroban rent dominate short
/// leases on Testnet; the buffer here keeps the entry alive through expiry, the
/// 24-hour grace window, and a day of slack for the consumer's revoke call.
///
/// `create_lease` caps `duration_secs` at `MAX_LEASE_DURATION_SECS`, so a
/// well-formed lease can never ask for more than 552,960 ledgers and the clamp
/// below never truncates one. What it does bound is a lease whose `expires_at`
/// says otherwise — an entry carried in by an upgrade, or one created after a
/// future raise of the duration cap — whose ask would otherwise grow in
/// proportion to a value no caller can police.
pub(crate) fn lease_ttl_extend(env: &Env, lease: &Lease) -> u32 {
    let now = env.ledger().timestamp();
    let remaining_secs = lease
        .expires_at
        .saturating_sub(now)
        .saturating_add(SETTLE_GRACE_PERIOD_SECS);
    let ledgers = remaining_secs / LEDGER_CLOSE_SECS;
    let extend = ledgers.saturating_add(LEDGER_BUMP_THRESHOLD as u64);
    extend.min(ttl_ceiling(env) as u64) as u32
}

/// Pure lookup: reads a lease and touches no storage metadata.
///
/// A lease that needs to outlive its current horizon is kept alive by
/// [`crate::KeyLeaseRegistry::bump_lease`], not by looking at it.
pub fn get_lease(env: &Env, lease_id: u64) -> Result<Lease, Error> {
    let key = DataKey::Lease(lease_id);
    let val: Val = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(Error::LeaseNotFound)?;

    // Decide which shape is stored *before* decoding: the derive unpacks an exact
    // field-name key set and the host escalates a size mismatch instead of
    // returning a recoverable error.
    let map = Map::<Symbol, Val>::try_from_val(env, &val).map_err(|_| Error::LeaseNotFound)?;
    if map.contains_key(Symbol::new(env, "reference_hash")) {
        return Lease::try_from_val(env, &val).map_err(|_| Error::LeaseNotFound);
    }
    if map.contains_key(Symbol::new(env, "created_at")) {
        if map.len() != PRE_REFERENCE_LEASE_FIELDS {
            return Err(Error::LeaseNotFound);
        }
        // A lease written before `reference_hash` existed: no reference was
        // supplied, so report the all-zero absent value.
        let legacy =
            PreReferenceLease::try_from_val(env, &val).map_err(|_| Error::LeaseNotFound)?;
        return Ok(Lease {
            lease_id: legacy.lease_id,
            service_id: legacy.service_id,
            consumer: legacy.consumer,
            allocated_calls: legacy.allocated_calls,
            used_calls: legacy.used_calls,
            created_at: legacy.created_at,
            expires_at: legacy.expires_at,
            locked_deposit: legacy.locked_deposit,
            settled: legacy.settled,
            reference_hash: BytesN::from_array(env, &[0u8; 32]),
        });
    }
    if map.len() != LEGACY_LEASE_FIELDS {
        // Neither a current nor a pre-`created_at` lease entry.
        return Err(Error::LeaseNotFound);
    }

    // A lease written before `created_at` existed. Its creation time is not
    // recoverable from storage, so report `0` (unknown) rather than failing a
    // settlement or refund that is still owed.
    let legacy = LegacyLease::try_from_val(env, &val).map_err(|_| Error::LeaseNotFound)?;
    Ok(Lease {
        lease_id: legacy.lease_id,
        service_id: legacy.service_id,
        consumer: legacy.consumer,
        allocated_calls: legacy.allocated_calls,
        used_calls: legacy.used_calls,
        created_at: 0,
        expires_at: legacy.expires_at,
        locked_deposit: legacy.locked_deposit,
        settled: legacy.settled,
        reference_hash: BytesN::from_array(env, &[0u8; 32]),
    })
}

/// Test-only: rewrite a lease entry in the pre-`created_at` shape so the legacy
/// decode path in [`get_lease`] can be exercised.
#[cfg(test)]
pub(crate) fn save_legacy_lease_for_test(env: &Env, lease: &Lease) {
    let legacy = LegacyLease {
        lease_id: lease.lease_id,
        service_id: lease.service_id,
        consumer: lease.consumer.clone(),
        allocated_calls: lease.allocated_calls,
        used_calls: lease.used_calls,
        expires_at: lease.expires_at,
        locked_deposit: lease.locked_deposit,
        settled: lease.settled,
    };
    env.storage()
        .persistent()
        .set(&DataKey::Lease(lease.lease_id), &legacy);
}

/// Test-only: rewrite a lease entry in the pre-`reference_hash` shape so the
/// legacy decode path in [`get_lease`] can be exercised.
#[cfg(test)]
pub(crate) fn save_pre_reference_lease_for_test(env: &Env, lease: &Lease) {
    let legacy = PreReferenceLease {
        lease_id: lease.lease_id,
        service_id: lease.service_id,
        consumer: lease.consumer.clone(),
        allocated_calls: lease.allocated_calls,
        used_calls: lease.used_calls,
        expires_at: lease.expires_at,
        locked_deposit: lease.locked_deposit,
        settled: lease.settled,
        created_at: lease.created_at,
    };
    env.storage()
        .persistent()
        .set(&DataKey::Lease(lease.lease_id), &legacy);
}

// ---------------------------------------------------------------------------
// Settlements
// ---------------------------------------------------------------------------

pub fn save_settlement(env: &Env, settlement: &Settlement) {
    let key = DataKey::Settlement(settlement.lease_id);
    env.storage().persistent().set(&key, settlement);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);

    let index_key = DataKey::PendingSettlements;
    let mut ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&index_key)
        .unwrap_or(Vec::new(env));
    if settlement.state == crate::types::SettlementState::Pending
        && !ids.iter().any(|id| id == settlement.lease_id)
    {
        ids.push_back(settlement.lease_id);
        env.storage().persistent().set(&index_key, &ids);
        env.storage().persistent().extend_ttl(
            &index_key,
            LEDGER_BUMP_THRESHOLD,
            LEDGER_BUMP_EXTEND,
        );
    } else if settlement.state != crate::types::SettlementState::Pending {
        let mut retained = Vec::new(env);
        for id in ids.iter() {
            if id != settlement.lease_id {
                retained.push_back(id);
            }
        }
        env.storage().persistent().set(&index_key, &retained);
        env.storage().persistent().extend_ttl(
            &index_key,
            LEDGER_BUMP_THRESHOLD,
            LEDGER_BUMP_EXTEND,
        );
    }
}

pub fn save_partial_settlement(env: &Env, lease_id: u64, partial: &PartialSettlement) {
    let key = DataKey::PartialSettlement(lease_id);
    env.storage().persistent().set(&key, partial);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
}

pub fn get_partial_settlement(env: &Env, lease_id: u64) -> Option<PartialSettlement> {
    env.storage()
        .persistent()
        .get(&DataKey::PartialSettlement(lease_id))
}

pub fn remove_partial_settlement(env: &Env, lease_id: u64) {
    env.storage()
        .persistent()
        .remove(&DataKey::PartialSettlement(lease_id));
}

pub fn get_settlements_ready(env: &Env, start: u64, limit: u32) -> SettlementPage {
    let ids: Vec<u64> = env
        .storage()
        .persistent()
        .get(&DataKey::PendingSettlements)
        .unwrap_or(Vec::new(env));
    let mut settlements = Vec::new(env);
    let mut next = start.max(1);
    let end = next.saturating_add(limit as u64);
    let now = env.ledger().timestamp();

    while next < end {
        let Some(id) = ids.get(next.saturating_sub(1) as u32) else {
            break;
        };
        if let Some(settlement) = env
            .storage()
            .persistent()
            .get::<DataKey, Settlement>(&DataKey::Settlement(id))
        {
            if settlement.state == crate::types::SettlementState::Pending
                && now >= settlement.challengeable_until
            {
                settlements.push_back(settlement);
            }
        }
        next += 1;
    }

    SettlementPage {
        settlements,
        next_start: next,
        done: next > ids.len() as u64,
    }
}

/// Lock the protocol fee for a proposed settlement.
///
/// Kept in its own persistent entry so [`Settlement`]'s stored shape does not
/// change; the entry follows the same TTL policy as the settlement it belongs to.
pub fn save_settlement_fee(env: &Env, lease_id: u64, fee: &SettlementFee) {
    let key = DataKey::SettlementFee(lease_id);
    env.storage().persistent().set(&key, fee);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
}

/// Protocol fee locked in for `lease_id`, if the proposal carries one.
///
/// The read extends the entry alongside the settlement it is released with.
pub fn get_settlement_fee(env: &Env, lease_id: u64) -> Option<SettlementFee> {
    let key = DataKey::SettlementFee(lease_id);
    let fee = env.storage().persistent().get(&key);
    if fee.is_some() {
        env.storage()
            .persistent()
            .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
    }
    fee
}

// ---------------------------------------------------------------------------
// Derived per-entity state: settlement stats and revocation markers
// ---------------------------------------------------------------------------
//
// Both keys below describe an entity that already has its own entry, and both
// are additive: neither changes the layout of `Service` or `Lease`, so entries
// written by an earlier Wasm keep decoding. Their TTL policy is therefore
// "stay readable at least as long as the entity they describe":
//
// * `ServiceStats` uses the generic persistent policy
//   (`LEDGER_BUMP_THRESHOLD` / `LEDGER_BUMP_EXTEND`, ~30 days) and is rewritten
//   by every settlement, so a service that is still being leased cannot age out
//   mid-life. If an entry does age out — a service idle for thirty days —
//   `get_service_stats` reads [`ServiceStats::zero`]. The counters are a
//   convenience over the ledger; `lease_settled` stays the authoritative record.
// * `LeaseRevoked` is extended with `lease_ttl_extend`, the horizon the lease
//   entry itself is given in the same transaction, so any lease that is still
//   readable always has its marker readable.
//
// Both reads are pure, in line with `get_service` and `get_lease`: neither
// extends anything. Longevity comes from the write that created the entry, so a
// query never bills the caller for rent on state it only wanted to look at.
//
// Neither key has a user-controlled lifetime: the marker is written once per
// lease by `revoke_expired_lease`, and the counters only move inside
// `settle_lease`, so no caller can grow storage without bound.

/// Pure lookup: reads a service's cumulative totals and touches no storage
/// metadata.
///
/// The entry is kept alive by [`record_settlement`], not by reading it, so a
/// stats query costs the caller rent for nothing it cannot report another way.
pub fn get_service_stats(env: &Env, service_id: u64) -> ServiceStats {
    let key = DataKey::ServiceStats(service_id);
    env.storage()
        .persistent()
        .get(&key)
        // A service with no settlement has no entry yet, and reads as zero.
        .unwrap_or(ServiceStats::zero())
}

/// Add one provider settlement to its service's cumulative totals.
///
/// Totals are checked, never saturating: a silently clamped revenue counter is
/// worse for a reporter than a reverted settlement. The bound is arithmetic,
/// not economic — with `MAX_RATE_PER_CALL` capping one settlement's payout
/// below 2^72, overflowing `total_payout` would take ~4 × 10^16 such
/// settlements, i.e. far more tokens than exist.
pub fn record_settlement(
    env: &Env,
    service_id: u64,
    settled_calls: u32,
    payout: i128,
) -> Result<(), Error> {
    let key = DataKey::ServiceStats(service_id);
    let mut stats: ServiceStats = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or(ServiceStats::zero());

    stats.settled_leases = stats.settled_leases.checked_add(1).ok_or(Error::Overflow)?;
    stats.settled_calls = stats
        .settled_calls
        .checked_add(settled_calls as u64)
        .ok_or(Error::Overflow)?;
    stats.total_payout = stats
        .total_payout
        .checked_add(payout)
        .ok_or(Error::Overflow)?;

    env.storage().persistent().set(&key, &stats);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
    Ok(())
}

/// Pure lookup for lifetime totals across all of a provider's services.
pub fn get_provider_stats(env: &Env, provider: &Address) -> ProviderStats {
    env.storage()
        .persistent()
        .get(&DataKey::ProviderStats(provider.clone()))
        .unwrap_or(ProviderStats::zero())
}

/// Add a finalized settlement to provider-level totals.
pub fn record_provider_settlement(
    env: &Env,
    provider: &Address,
    settled_calls: u32,
    payout: i128,
) -> Result<(), Error> {
    let key = DataKey::ProviderStats(provider.clone());
    let mut stats: ProviderStats = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or(ProviderStats::zero());
    stats.settled_leases = stats.settled_leases.checked_add(1).ok_or(Error::Overflow)?;
    stats.settled_calls = stats
        .settled_calls
        .checked_add(settled_calls as u64)
        .ok_or(Error::Overflow)?;
    stats.total_payout = stats
        .total_payout
        .checked_add(payout)
        .ok_or(Error::Overflow)?;
    env.storage().persistent().set(&key, &stats);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
    Ok(())
}

/// Record the call and payout portion of an active partial settlement.
/// It does not increment settled_leases because the lease remains active.
pub fn record_partial_settlement(
    env: &Env,
    service_id: u64,
    provider: &Address,
    settled_calls: u32,
    payout: i128,
) -> Result<(), Error> {
    let service_key = DataKey::ServiceStats(service_id);
    let mut service_stats: ServiceStats = env
        .storage()
        .persistent()
        .get(&service_key)
        .unwrap_or(ServiceStats::zero());
    service_stats.settled_calls = service_stats
        .settled_calls
        .checked_add(settled_calls as u64)
        .ok_or(Error::Overflow)?;
    service_stats.total_payout = service_stats
        .total_payout
        .checked_add(payout)
        .ok_or(Error::Overflow)?;
    env.storage().persistent().set(&service_key, &service_stats);
    env.storage()
        .persistent()
        .extend_ttl(&service_key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);

    let provider_key = DataKey::ProviderStats(provider.clone());
    let mut provider_stats: ProviderStats = env
        .storage()
        .persistent()
        .get(&provider_key)
        .unwrap_or(ProviderStats::zero());
    provider_stats.settled_calls = provider_stats
        .settled_calls
        .checked_add(settled_calls as u64)
        .ok_or(Error::Overflow)?;
    provider_stats.total_payout = provider_stats
        .total_payout
        .checked_add(payout)
        .ok_or(Error::Overflow)?;
    env.storage()
        .persistent()
        .set(&provider_key, &provider_stats);
    env.storage()
        .persistent()
        .extend_ttl(&provider_key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
    Ok(())
}

/// Record that `lease` was reclaimed by its consumer instead of settled.
pub fn mark_lease_revoked(env: &Env, lease: &Lease) {
    let key = DataKey::LeaseRevoked(lease.lease_id);
    env.storage().persistent().set(&key, &true);
    env.storage().persistent().extend_ttl(
        &key,
        LEDGER_BUMP_THRESHOLD,
        lease_ttl_extend(env, lease),
    );
}

/// Pure lookup: whether `lease` was reclaimed by its consumer rather than
/// settled by its provider.
///
/// No extension here. The marker was given the same horizon as the lease entry
/// in the transaction that wrote it, and `bump_lease` refuses a lease this
/// settled — so the marker can never outlive the entry it describes, and reading
/// it cannot buy anything the lease does not already have.
pub fn is_lease_revoked(env: &Env, lease: &Lease) -> bool {
    let key = DataKey::LeaseRevoked(lease.lease_id);
    env.storage().persistent().get(&key) == Some(true)
}

// ---------------------------------------------------------------------------
// Early-cancellation requests
// ---------------------------------------------------------------------------

pub fn save_cancel_request(env: &Env, request: &CancelRequest) {
    let key = DataKey::CancelRequest(request.lease_id);
    env.storage().persistent().set(&key, request);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
}

// ---------------------------------------------------------------------------
// Two-step lease transfers
// ---------------------------------------------------------------------------

/// Store a pending lease transfer, replacing any previous proposal for the
/// same lease, and keep the entry alive on the standard persistent horizon.
pub fn set_pending_lease_transfer(env: &Env, pending: &PendingLeaseTransfer) {
    let key = DataKey::PendingLeaseTransfer(pending.lease_id);
    env.storage().persistent().set(&key, pending);
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
}

/// Pure lookup for a lease's pending transfer proposal. An absent entry means
/// no transfer is pending; reads extend nothing.
pub fn get_pending_lease_transfer(env: &Env, lease_id: u64) -> Option<PendingLeaseTransfer> {
    env.storage()
        .persistent()
        .get(&DataKey::PendingLeaseTransfer(lease_id))
}

/// Remove a pending lease transfer after acceptance, cancellation, or a
/// terminal lease action (settlement, revocation, or a direct transfer).
pub fn remove_pending_lease_transfer(env: &Env, lease_id: u64) {
    env.storage()
        .persistent()
        .remove(&DataKey::PendingLeaseTransfer(lease_id));
}

/// Look up a settlement without refreshing either its own TTL or the fee TTL.
pub fn peek_settlement(env: &Env, lease_id: u64) -> Option<Settlement> {
    env.storage()
        .persistent()
        .get(&DataKey::Settlement(lease_id))
}

pub fn get_settlement(env: &Env, lease_id: u64) -> Result<Settlement, Error> {
    let key = DataKey::Settlement(lease_id);
    let settlement = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(Error::SettlementNotFound)?;
    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
    // Keep the locked fee alive with the proposal it belongs to: if only the
    // settlement entry were extended, a long-pending proposal could outlive its
    // fee and finalize without paying the withheld amount.
    let fee_key = DataKey::SettlementFee(lease_id);
    if env.storage().persistent().has(&fee_key) {
        env.storage()
            .persistent()
            .extend_ttl(&fee_key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
    }
    Ok(settlement)
}

#[contracttype]
struct LegacyCancelRequest {
    lease_id: u64,
    requested_at: u64,
}

pub fn get_cancel_request(env: &Env, lease_id: u64) -> Option<CancelRequest> {
    let key = DataKey::CancelRequest(lease_id);
    let val: Val = env.storage().persistent().get(&key)?;
    let map = Map::<Symbol, Val>::try_from_val(env, &val).ok()?;

    let request = if map.contains_key(Symbol::new(env, "expires_at")) {
        CancelRequest::try_from_val(env, &val).ok()?
    } else {
        let legacy = LegacyCancelRequest::try_from_val(env, &val).ok()?;
        CancelRequest {
            lease_id: legacy.lease_id,
            requested_at: legacy.requested_at,
            expires_at: legacy
                .requested_at
                .saturating_add(crate::CANCEL_REQUEST_VALIDITY_SECS),
        }
    };

    if env.ledger().timestamp() >= request.expires_at {
        env.storage().persistent().remove(&key);
        return None;
    }

    env.storage()
        .persistent()
        .extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
    Some(request)
}

pub fn peek_cancel_request(env: &Env, lease_id: u64) -> Option<CancelRequest> {
    let val: Val = env
        .storage()
        .persistent()
        .get(&DataKey::CancelRequest(lease_id))?;
    let map = Map::<Symbol, Val>::try_from_val(env, &val).ok()?;
    if map.contains_key(Symbol::new(env, "expires_at")) {
        CancelRequest::try_from_val(env, &val).ok()
    } else {
        let legacy = LegacyCancelRequest::try_from_val(env, &val).ok()?;
        Some(CancelRequest {
            lease_id: legacy.lease_id,
            requested_at: legacy.requested_at,
            expires_at: legacy
                .requested_at
                .saturating_add(crate::CANCEL_REQUEST_VALIDITY_SECS),
        })
    }
}

pub fn remove_cancel_request(env: &Env, lease_id: u64) {
    env.storage()
        .persistent()
        .remove(&DataKey::CancelRequest(lease_id));
}

/// Read up to `limit` lease entries from `start`, ascending by id.
///
/// Same bounded-window shape as [`services_page`]: the ids are `1..=
/// lease_count`, a lease whose entry was evicted is skipped, and no TTL is
/// extended by looking at one. Callers that need a lease to stay readable use
/// [`crate::KeyLeaseRegistry::bump_lease`].
pub fn leases_page(env: &Env, start: u64, limit: u32) -> LeasePage {
    let count = lease_count(env);
    let first = start.max(1);
    let end = first.saturating_add(limit as u64);
    let mut leases = Vec::new(env);
    let mut next = first;

    while next < end && next <= count {
        if let Some(lease) = env.storage().persistent().get(&DataKey::Lease(next)) {
            leases.push_back(lease);
        }
        next += 1;
    }

    LeasePage {
        leases,
        next_start: next,
        done: next > count,
    }
}

pub fn usage_delegate(env: &Env, id: u64) -> Option<Address> {
    env.storage().persistent().get(&DataKey::UsageDelegate(id))
}

pub fn save_usage_delegate(env: &Env, lease: &Lease, delegate: Option<&Address>) {
    let key = DataKey::UsageDelegate(lease.lease_id);
    let store = env.storage().persistent();
    if let Some(address) = delegate {
        store.set(&key, address);
        store.extend_ttl(&key, LEDGER_BUMP_THRESHOLD, lease_ttl_extend(env, lease));
    } else {
        store.remove(&key);
    }
}

// Each bit selects one of 64 children. Eleven levels cover u64 ids, so
// neither insertion nor removal depends on the number or age of challenges.
const ROOT_SHIFT: u32 = 60;

pub fn index_challenge(env: &Env, id: u64, mut present: bool) {
    let store = env.storage().persistent();
    for shift in (0..=ROOT_SHIFT).step_by(6) {
        let prefix = (id >> shift) & !63;
        let key = DataKey::Challenges(shift, prefix << shift);
        let bit = 1u64 << ((id >> shift) & 63);
        let old: u64 = store.get(&key).unwrap_or_default();
        let bits = if present { old | bit } else { old & !bit };
        present = bits != 0;
        if present {
            store.set(&key, &bits);
            store.extend_ttl(&key, LEDGER_BUMP_THRESHOLD, LEDGER_BUMP_EXTEND);
        } else {
            store.remove(&key);
        }
    }
}

/// Visit populated subtrees in order. Charge stale candidates to the same
/// budget as live ones so a read can never degenerate into an unbounded scan.
pub fn challenge_page(env: &Env, after: u64, mut limit: u32) -> crate::ChallengePage {
    let mut page = crate::ChallengePage {
        lease_ids: Vec::new(env),
        next: after,
        done: true,
    };
    if let Some(first) = after.checked_add(1) {
        // Count both index nodes and settlements. Reserve footprint space for
        // the contract instance, Wasm and caller even on very sparse pages.
        let mut reads_left = 80;
        visit_challenges(
            env,
            ROOT_SHIFT,
            0,
            first,
            &mut page,
            &mut limit,
            &mut reads_left,
        );
    }
    page
}

fn visit_challenges(
    env: &Env,
    shift: u32,
    prefix: u64,
    first: u64,
    page: &mut crate::ChallengePage,
    remaining: &mut u32,
    reads_left: &mut u32,
) {
    *reads_left -= 1;
    let key = DataKey::Challenges(shift, prefix);
    let Some(mut bits) = env.storage().persistent().get::<_, u64>(&key) else {
        // A missing subtree cannot contain any readable index entries.
        *remaining -= 1;
        if shift != ROOT_SHIFT {
            page.next = prefix | ((1u64 << (shift + 6)) - 1);
        }
        return;
    };
    bits &= u64::MAX << (first.saturating_sub(prefix) >> shift);
    while bits != 0 {
        if *remaining == 0 || *reads_left == 0 {
            page.done = false;
            return;
        }
        let id = prefix | ((bits.trailing_zeros() as u64) << shift);
        bits &= bits - 1;
        if shift != 0 {
            visit_challenges(env, shift - 6, id, first, page, remaining, reads_left);
        } else {
            *remaining -= 1;
            *reads_left -= 1;
            page.next = id;
            if peek_settlement(env, id)
                .is_some_and(|s| s.state == crate::SettlementState::Challenged)
            {
                page.lease_ids.push_back(id);
            }
        }
    }
}
