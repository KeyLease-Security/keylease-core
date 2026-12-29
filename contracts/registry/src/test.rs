extern crate std;

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype,
    testutils::{
        storage::{Instance as _, Persistent as _},
        Address as _, Events as _, Ledger as _, MockAuth, MockAuthInvoke,
    },
    token, xdr, Address, Bytes, BytesN, Env, Event, IntoVal, Map, String, Symbol, TryFromVal, Val,
    Vec,
};

use keylease_mock_token::{MockToken, MockTokenClient};

use crate::events::{
    AdminTransferAccepted, AdminTransferCanceled, AdminTransferProposed, ContractUpgraded,
    EmergencyPaused, EmergencyUnpaused, EscrowCapSet, EscrowTokenSet, LeaseCancellationRejected,
    LeaseCancellationRequested, LeaseCancellationWithdrawn, LeaseCancelled,
    LeaseChallengeCancelled, LeaseChallengeResolved, LeaseChallenged, LeaseCreated, LeaseDelegated,
    LeaseRevoked, LeaseSettled, LeaseSettlementProposed, LeaseTransferAccepted,
    LeaseTransferCanceled, LeaseTransferProposed, LeaseTransferred, ProtocolFeeSet,
    RegistryInitialized, SchemaMigrated, ServiceAttestorSet, ServiceAttestorsSet,
    ServiceOpenLeaseLimitSet, ServiceRateUpdated, ServiceRegistered, ServiceRetired,
    ServiceStatusChanged, UpgradeCancelled, UpgradeProposed, EVENT_SCHEMA_VERSION,
};
use crate::storage::{
    self, DataKey, LEDGER_BUMP_EXTEND, LEDGER_BUMP_THRESHOLD, LEGACY_SCHEMA_VERSION,
    MAX_ENTRY_TTL_LEDGERS,
};
use crate::test_ed25519;
use crate::test_wasm::UPGRADE_TEST_WASM;
use crate::types::{
    AttestorSet, AttestorSignature, Service, ServiceStats, ThresholdUsageAttestation,
    UsageAttestation,
};
use crate::MAX_ATTESTATION_VALIDITY_SECS;
use crate::{
    usage_attestation_message, Error, KeyLeaseRegistry, KeyLeaseRegistryClient, Lease, LeaseStatus,
    PendingAdminTransfer, PendingLeaseTransfer, SettlementState, ADMIN_TRANSFER_WINDOW_SECS,
    ATTESTATION_MESSAGE_LEN, CHALLENGE_WINDOW_SECS, FEE_CHANGE_DELAY_SECS,
    LEASE_TRANSFER_WINDOW_SECS, MAX_ATTESTOR_SET_SIZE, MAX_LEASE_DEPOSIT, MAX_LEASE_DURATION_SECS,
    MAX_PAGE_SIZE, MAX_PROTOCOL_FEE_BPS, MAX_RATE_PER_CALL, SCHEMA_VERSION, UPGRADE_DELAY_SECS,
};

/// Per-call rate used across the tests.
const RATE: i128 = 100;
/// Escrow funded to the consumer at setup.
const FUNDING: i128 = 1_000_000;
/// The 24h provider settlement grace period, mirrored from the contract.
const GRACE: u64 = 24 * 60 * 60;
/// Ledgers to jump so an entry extended to the bump target falls below the bump
/// threshold while keeping enough life left to stay readable.
const LEDGERS_PAST_BUMP_THRESHOLD: u32 = LEDGER_BUMP_EXTEND - 5_000;

/// A registry address whose 32-byte contract id is `byte` repeated.
fn vector_contract(env: &Env, byte: u8) -> Address {
    let strkey = match byte {
        0x00 => "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4",
        0x01 => "CAAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQC526",
        0x02 => "CABAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAFNSZ",
        0xc0 => "CDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBKN4",
        0xff => "CD7777777777777777777777777777777777777777777777777767GY",
        _ => panic!("no vector strkey for {byte:#x}"),
    };
    Address::from_str(env, strkey)
}

#[test]
fn test_usage_attestation_message_matches_documented_canonical_vector() {
    let env = Env::default();
    let contract = vector_contract(&env, 0xc0);
    let lease_id = 1u64;
    let service_id = 0x0102_0304_0506_0708u64;
    let verified_calls = 0x0a0b_0c0du32;
    let valid_until = 0x1112_1314_1516_1718u64;

    let message = crate::usage_attestation_message(
        &env,
        &contract,
        lease_id,
        service_id,
        verified_calls,
        valid_until,
    );
    let mut expected = std::vec::Vec::from(&b"keylease/usage-attestation/v2"[..]);
    expected.extend_from_slice(&[0xc0u8; 32]);
    expected.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    expected.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    expected.extend_from_slice(&[10, 11, 12, 13]);
    expected.extend_from_slice(&[17, 18, 19, 20, 21, 22, 23, 24]);
    assert_eq!(message, Bytes::from_slice(&env, &expected));
    assert_eq!(message.len() as usize, ATTESTATION_MESSAGE_LEN);
    assert_eq!(ATTESTATION_MESSAGE_LEN, 89);
}

#[test]
fn test_usage_attestation_message_pins_zero_and_max_width_big_endian() {
    let env = Env::default();
    assert_eq!(ATTESTATION_MESSAGE_LEN, 89);

    // All-zero fields still take their full fixed width, in big-endian order.
    let zero = usage_attestation_message(&env, &vector_contract(&env, 0), 0, 0, 0, 0);
    let mut expected_zero = std::vec::Vec::from(&b"keylease/usage-attestation/v2"[..]);
    expected_zero.extend_from_slice(&[0u8; 32 + 8 + 8 + 4 + 8]);
    assert_eq!(zero, Bytes::from_slice(&env, &expected_zero));
    assert_eq!(zero.len() as usize, ATTESTATION_MESSAGE_LEN);

    // Maximum-width fields are all 0xff, so no width or sign bit is lost.
    let max = usage_attestation_message(
        &env,
        &vector_contract(&env, 0xff),
        u64::MAX,
        u64::MAX,
        u32::MAX,
        u64::MAX,
    );
    let mut expected_max = std::vec::Vec::from(&b"keylease/usage-attestation/v2"[..]);
    expected_max.extend_from_slice(&[0xffu8; 32 + 8 + 8 + 4 + 8]);
    assert_eq!(max, Bytes::from_slice(&env, &expected_max));
    assert_eq!(max.len() as usize, ATTESTATION_MESSAGE_LEN);
}

#[test]
fn test_usage_attestation_message_differs_per_contract() {
    let env = Env::default();
    let a = usage_attestation_message(&env, &vector_contract(&env, 1), 1, 1, 1, 1);
    let b = usage_attestation_message(&env, &vector_contract(&env, 2), 1, 1, 1, 1);
    assert_ne!(a, b);
}

// ---------------------------------------------------------------------------
// Shared hostile SEP-41 test token helper (test-only; excluded from release Wasm)
// ---------------------------------------------------------------------------
//
// `HostileToken` is a parameterized SEP-41-shaped test token supporting two
// adversarial modes in one reusable contract:
//
// 1. **Fee-on-transfer** (`set_fee_bps(fee_bps)`): deducts `amount * fee_bps / 10_000`
//    from the recipient credit while debiting the full `amount` from the sender,
//    verifying that the registry rejects short transfers atomically with
//    `Error::InvalidTokenBehavior`.
// 2. **Re-entrancy** (`arm_reentry(registry, target)`): on the next `transfer`,
//    disarms itself and invokes the configured `ReentryTarget` on `registry`
//    before completing the balance move, recording whether the re-entrant call
//    was rejected (`blocked()`).
//
// Because `test.rs` is compiled only under `#[cfg(test)]`, none of this helper
// ships in the release Wasm artifact.

/// Configurable re-entrant callback invoked by [`HostileToken::transfer`].
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReentryTarget {
    /// Re-enter `settle_lease(provider, lease_id, 0)`.
    SettleLease(Address, u64),
    /// Re-enter `finalize_settlement(lease_id)`.
    FinalizeSettlement(u64),
    /// Re-enter `revoke_expired_lease(consumer, lease_id)`.
    RevokeExpiredLease(Address, u64),
    /// Re-enter `approve_early_cancel(provider, lease_id, verified_calls)`.
    ApproveEarlyCancellation(Address, u64, u32),
}

#[contracttype]
#[derive(Clone)]
enum HostileTokenKey {
    Registry,
    Target,
    Armed,
    Blocked,
    ReentryError,
    ReentryRecipient,
    FeeBps,
    Balance(Address),
}

/// Error codes returned by [`HostileToken`].
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum HostileTokenError {
    /// The source account does not hold enough tokens.
    InsufficientBalance = 1,
    /// An amount was zero or negative where a positive amount is required.
    InvalidAmount = 2,
    /// A balance would not fit in `i128` after the operation.
    Overflow = 3,
}

/// Parameterized hostile SEP-41 test token supporting fee-on-transfer and
/// configurable single-shot re-entrancy hooks.
#[contract]
pub struct HostileToken;

#[contractimpl]
impl HostileToken {
    /// Configure a fee-on-transfer rate in basis points (`0..=10_000`).
    pub fn set_fee_bps(env: Env, fee_bps: u32) {
        env.storage()
            .instance()
            .set(&HostileTokenKey::FeeBps, &fee_bps);
    }

    /// Arm a single-shot re-entrant call to `target` on `registry` during the
    /// next `transfer`.
    pub fn arm_reentry(env: Env, registry: Address, target: ReentryTarget) {
        env.storage()
            .instance()
            .set(&HostileTokenKey::Registry, &registry);
        env.storage()
            .instance()
            .set(&HostileTokenKey::Target, &target);
        env.storage().instance().set(&HostileTokenKey::Armed, &true);
        env.storage()
            .instance()
            .set(&HostileTokenKey::Blocked, &false);
        env.storage()
            .instance()
            .remove(&HostileTokenKey::ReentryError);
        env.storage()
            .instance()
            .remove(&HostileTokenKey::ReentryRecipient);
    }

    /// Arm the callback for a particular transfer destination, allowing a
    /// test to separately exercise each payout, fee and refund leg.
    pub fn arm_reentry_to(env: Env, registry: Address, target: ReentryTarget, recipient: Address) {
        Self::arm_reentry(env.clone(), registry, target);
        env.storage()
            .instance()
            .set(&HostileTokenKey::ReentryRecipient, &recipient);
    }

    pub fn mint(env: Env, to: Address, amount: i128) {
        let balance = read_hostile_balance(&env, &to);
        let balance = balance.checked_add(amount).unwrap();
        env.storage()
            .persistent()
            .set(&HostileTokenKey::Balance(to), &balance);
    }

    pub fn balance(env: Env, id: Address) -> i128 {
        read_hostile_balance(&env, &id)
    }

    pub fn transfer(
        env: Env,
        from: Address,
        to: Address,
        amount: i128,
    ) -> Result<(), HostileTokenError> {
        from.require_auth();
        if amount <= 0 {
            return Err(HostileTokenError::InvalidAmount);
        }

        let armed: bool = env
            .storage()
            .instance()
            .get(&HostileTokenKey::Armed)
            .unwrap_or(false);
        let recipient: Option<Address> = env
            .storage()
            .instance()
            .get(&HostileTokenKey::ReentryRecipient);
        if armed && recipient.as_ref().is_none_or(|recipient| recipient == &to) {
            // Disarm so the attack is attempted exactly once per transfer.
            env.storage()
                .instance()
                .set(&HostileTokenKey::Armed, &false);

            let registry: Address = env
                .storage()
                .instance()
                .get(&HostileTokenKey::Registry)
                .unwrap();
            let target: ReentryTarget = env
                .storage()
                .instance()
                .get(&HostileTokenKey::Target)
                .unwrap();

            let client = KeyLeaseRegistryClient::new(&env, &registry);
            let blocked = match target {
                ReentryTarget::SettleLease(provider, lease_id) => {
                    client.try_settle_lease(&provider, &lease_id, &0).is_err()
                }
                ReentryTarget::FinalizeSettlement(lease_id) => {
                    let result = client.try_finalize_settlement(&lease_id);
                    if let Err(Ok(err)) = &result {
                        env.storage()
                            .instance()
                            .set(&HostileTokenKey::ReentryError, &(*err as u32));
                    }
                    matches!(
                        result,
                        Err(Err(soroban_sdk::InvokeError::Abort))
                            | Err(Ok(Error::SettlementFinalized))
                    )
                }
                ReentryTarget::RevokeExpiredLease(consumer, lease_id) => {
                    let result = client.try_revoke_expired_lease(&consumer, &lease_id);
                    if let Err(Ok(err)) = &result {
                        env.storage()
                            .instance()
                            .set(&HostileTokenKey::ReentryError, &(*err as u32));
                    }
                    result.is_err()
                }
                ReentryTarget::ApproveEarlyCancellation(provider, lease_id, verified_calls) => {
                    let result =
                        client.try_approve_early_cancel(&provider, &lease_id, &verified_calls);
                    if let Err(Ok(err)) = &result {
                        env.storage()
                            .instance()
                            .set(&HostileTokenKey::ReentryError, &(*err as u32));
                    }
                    matches!(
                        result,
                        Err(Err(soroban_sdk::InvokeError::Abort))
                            | Err(Ok(Error::LeaseAlreadySettled))
                    )
                }
            };
            env.storage()
                .instance()
                .set(&HostileTokenKey::Blocked, &blocked);
        }

        move_hostile_balance(&env, &from, &to, amount)
    }

    /// The contract error code the last armed re-entrant call returned, if it
    /// was rejected by the registry itself rather than by the host.
    pub fn reentry_error(env: Env) -> Option<u32> {
        env.storage().instance().get(&HostileTokenKey::ReentryError)
    }

    /// Returns `true` if the last armed re-entrant call was rejected.
    pub fn blocked(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&HostileTokenKey::Blocked)
            .unwrap_or(false)
    }
}

fn read_hostile_balance(env: &Env, id: &Address) -> i128 {
    env.storage()
        .persistent()
        .get(&HostileTokenKey::Balance(id.clone()))
        .unwrap_or(0)
}

fn move_hostile_balance(
    env: &Env,
    from: &Address,
    to: &Address,
    amount: i128,
) -> Result<(), HostileTokenError> {
    let from_balance = read_hostile_balance(env, from);
    if from_balance < amount {
        return Err(HostileTokenError::InsufficientBalance);
    }
    let fee_bps: u32 = env
        .storage()
        .instance()
        .get(&HostileTokenKey::FeeBps)
        .unwrap_or(0);
    let fee = amount
        .checked_mul(i128::from(fee_bps))
        .ok_or(HostileTokenError::Overflow)?
        / 10_000;
    let received = amount - fee;

    let to_balance = read_hostile_balance(env, to);
    let new_to_balance = to_balance
        .checked_add(received)
        .ok_or(HostileTokenError::Overflow)?;
    env.storage().persistent().set(
        &HostileTokenKey::Balance(from.clone()),
        &(from_balance - amount),
    );
    env.storage()
        .persistent()
        .set(&HostileTokenKey::Balance(to.clone()), &new_to_balance);
    Ok(())
}

struct HostileCtx<'a> {
    registry: KeyLeaseRegistryClient<'a>,
    token: HostileTokenClient<'a>,
    admin: Address,
    provider: Address,
    consumer: Address,
}

impl HostileCtx<'_> {
    fn registry_id(&self) -> Address {
        self.registry.address.clone()
    }
}

/// Deploy a [`HostileToken`] and registry, wire them together, and fund the consumer.
fn setup_hostile(env: &Env) -> (HostileCtx<'_>, u64) {
    env.mock_all_auths();
    let admin = Address::generate(env);
    let provider = Address::generate(env);
    let consumer = Address::generate(env);

    let token_id = env.register(HostileToken, ());
    let token = HostileTokenClient::new(env, &token_id);

    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(env, &registry_id);
    registry.init(&admin);
    registry.set_token(&admin, &token_id);
    token.mint(&consumer, &FUNDING);

    let service_id = registry.register_service(&provider, &RATE, &endpoint_hash(env));
    (
        HostileCtx {
            registry,
            token,
            admin,
            provider,
            consumer,
        },
        service_id,
    )
}

struct Ctx<'a> {
    registry: KeyLeaseRegistryClient<'a>,
    token: MockTokenClient<'a>,
    admin: Address,
    provider: Address,
    consumer: Address,
}

impl Ctx<'_> {
    fn registry_id(&self) -> Address {
        self.registry.address.clone()
    }
}

/// Deploy a mock token and registry, wire them together, fund the consumer.
fn setup(env: &Env) -> Ctx<'_> {
    env.mock_all_auths();

    let admin = Address::generate(env);
    let provider = Address::generate(env);
    let consumer = Address::generate(env);

    let token_id = env.register(MockToken, ());
    let token = MockTokenClient::new(env, &token_id);
    token.init(&admin);
    token.mint(&consumer, &FUNDING);

    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(env, &registry_id);
    registry.init(&admin);
    registry.set_token(&admin, &token_id);

    Ctx {
        registry,
        token,
        admin,
        provider,
        consumer,
    }
}

#[test]
fn registry_views_report_missing_configuration_until_set() {
    let env = Env::default();
    env.mock_all_auths();
    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);

    assert_eq!(registry.try_get_admin(), Err(Ok(Error::NotInitialized)));
    assert_eq!(registry.try_get_token(), Err(Ok(Error::TokenNotSet)));

    let admin = Address::generate(&env);
    registry.init(&admin);
    assert_eq!(registry.get_admin(), admin);
    assert_eq!(registry.try_get_token(), Err(Ok(Error::TokenNotSet)));

    let token_id = env.register(MockToken, ());
    registry.set_token(&admin, &token_id);
    assert_eq!(registry.get_token(), token_id);
}

/// A test-only contract that is not a token: it exports no `balance` method,
/// so the `set_token` SEP-41 probe must reject it.
#[contract]
pub struct NotAToken;

#[contractimpl]
impl NotAToken {
    /// Dummy entry point so the contract is a valid Soroban contract.
    pub fn ping(_env: Env) {}
}

/// Ready-to-use registry: initialized, token configured, consumer funded and
/// one active service registered.
///
/// Ledger time is deliberately *not* touched here. Every test sets its own
/// timestamp so timing assumptions stay visible at the call site.
fn setup_with_service(env: &Env) -> (Ctx<'_>, u64) {
    let ctx = setup(env);
    let service_id = ctx
        .registry
        .register_service(&ctx.provider, &RATE, &endpoint_hash(env));
    (ctx, service_id)
}

fn endpoint_hash(env: &Env) -> BytesN<32> {
    BytesN::from_array(env, &[7u8; 32])
}

fn register_default_service(env: &Env, ctx: &Ctx) -> u64 {
    ctx.registry
        .register_service(&ctx.provider, &RATE, &endpoint_hash(env))
}

// ---------------------------------------------------------------------------
// Event helpers
// ---------------------------------------------------------------------------

/// Assert that the last contract invocation emitted exactly `event`, published by
/// `contract`, with the topics and payload `#[contractevent]` generates.
fn assert_single_event<E: Event>(env: &Env, contract: &Address, event: &E) {
    let expected = Vec::from_array(
        env,
        [(contract.clone(), event.topics(env), event.data(env))],
    );
    assert_eq!(env.events().all(), expected);
}

/// Finalize a proposed settlement without changing the ledger time the caller
/// is testing. The challenge window has to close before funds can move.
fn finalize_after_challenge_window(env: &Env, ctx: &Ctx, lease_id: &u64) {
    let now = env.ledger().timestamp();
    let until = ctx.registry.get_settlement(lease_id).challengeable_until;
    env.ledger().set_timestamp(until);
    ctx.registry.finalize_settlement(lease_id);
    env.ledger().set_timestamp(now);
}

// ---------------------------------------------------------------------------
// Initialization & configuration
// ---------------------------------------------------------------------------

#[test]
fn test_init_configures_admin_and_token() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(ctx.registry.get_admin(), ctx.admin);
    assert_eq!(ctx.registry.get_token(), ctx.token.address);
    assert_eq!(ctx.registry.service_count(), 0);
    assert_eq!(ctx.registry.lease_count(), 0);
    assert_eq!(ctx.registry.get_protocol_fee(), (0, None));
}

#[test]
fn test_double_init_is_rejected() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry.try_init(&ctx.admin),
        Err(Ok(Error::AlreadyInitialized))
    );
}

#[test]
fn test_set_token_is_admin_only() {
    let env = Env::default();
    let ctx = setup(&env);
    let impostor = Address::generate(&env);

    assert_eq!(
        ctx.registry.try_set_token(&impostor, &ctx.token.address),
        Err(Ok(Error::Unauthorized))
    );
}

// ---------------------------------------------------------------------------
// Service registration
// ---------------------------------------------------------------------------

#[test]
fn test_set_token_first_time_and_change_are_recorded() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);
    registry.init(&admin);

    // First configuration: stored and announced. Assert the event before any
    // other contract call, because `env.events()` reflects the last invocation.
    let first = env.register(MockToken, ());
    registry.set_token(&admin, &first);
    assert_single_event(
        &env,
        &registry_id,
        &EscrowTokenSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
            token: first.clone(),
        },
    );
    assert_eq!(registry.get_token(), first);

    // A genuine migration to a different token is still recorded and announced.
    let second = env.register(MockToken, ());
    registry.set_token(&admin, &second);
    assert_single_event(
        &env,
        &registry_id,
        &EscrowTokenSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
            token: second.clone(),
        },
    );
    assert_eq!(registry.get_token(), second);
}

#[test]
fn test_set_token_is_a_noop_when_unchanged() {
    let env = Env::default();
    let ctx = setup(&env);

    let registry_id = ctx.registry_id();
    let ttl_before = env.as_contract(&registry_id, || env.storage().instance().get_ttl());

    // `setup` already configured this exact token; repeating it must not write
    // storage, bump the TTL, or publish a misleading `escrow_token_set` event.
    ctx.registry.set_token(&ctx.admin, &ctx.token.address);

    // Check the event first: another contract call would replace this buffer.
    assert_eq!(env.events().all(), Vec::new(&env));
    let ttl_after = env.as_contract(&registry_id, || env.storage().instance().get_ttl());
    assert_eq!(ttl_after, ttl_before);
    assert_eq!(ctx.registry.get_token(), ctx.token.address);
}

#[test]
fn test_set_token_rejects_registry_self_reference() {
    let env = Env::default();
    let ctx = setup(&env);
    let registry_id = ctx.registry_id();
    let token_before = ctx.registry.get_token();

    assert_eq!(
        ctx.registry.try_set_token(&ctx.admin, &registry_id),
        Err(Ok(Error::InvalidToken))
    );
    assert!(
        env.events().all().events().is_empty(),
        "rejected self-reference must not emit an event"
    );
    assert_eq!(ctx.registry.get_token(), token_before);
}

#[test]
fn test_set_token_rejects_non_token_contract() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);
    registry.init(&admin);

    let not_token = env.register(NotAToken, ());
    assert_eq!(
        registry.try_set_token(&admin, &not_token),
        Err(Ok(Error::InvalidTokenInterface))
    );
    assert!(
        env.events().all().events().is_empty(),
        "failed token probe must not emit an event"
    );
    assert_eq!(registry.try_get_token(), Err(Ok(Error::TokenNotSet)));
}

#[test]
fn test_set_token_accepts_mock_token_and_sac() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);
    registry.init(&admin);

    let mock_id = env.register(MockToken, ());
    MockTokenClient::new(&env, &mock_id).init(&admin);
    registry.set_token(&admin, &mock_id);
    assert_eq!(registry.get_token(), mock_id);

    let sac_id = env
        .register_stellar_asset_contract_v2(admin.clone())
        .address();
    registry.set_token(&admin, &sac_id);
    assert_eq!(registry.get_token(), sac_id);
}

#[test]
fn test_register_service_assigns_incrementing_ids() {
    let env = Env::default();
    let ctx = setup(&env);

    let first = register_default_service(&env, &ctx);
    let second = register_default_service(&env, &ctx);

    assert_eq!(first, 1);
    assert_eq!(second, 2);
    assert_eq!(ctx.registry.service_count(), 2);

    let service = ctx.registry.get_service(&first);
    assert_eq!(service.service_id, first);
    assert_eq!(service.provider, ctx.provider);
    assert_eq!(service.rate_per_call, RATE);
    assert!(service.is_active);
    assert_eq!(service.endpoint_hash, endpoint_hash(&env));
}

#[test]
fn test_register_service_rejects_non_positive_rate() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &0, &endpoint_hash(&env)),
        Err(Ok(Error::InvalidRate))
    );
    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &-1, &endpoint_hash(&env)),
        Err(Ok(Error::InvalidRate))
    );
    assert_eq!(ctx.registry.service_count(), 0);
}

#[test]
fn test_register_service_rejects_all_zero_endpoint_hash() {
    let env = Env::default();
    let ctx = setup(&env);
    let zero = BytesN::from_array(&env, &[0u8; 32]);

    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &RATE, &zero),
        Err(Ok(Error::InvalidEndpointHash))
    );
    assert_eq!(ctx.registry.service_count(), 0);
}

#[test]
fn test_register_service_accepts_a_single_nonzero_endpoint_hash_byte() {
    let env = Env::default();
    let ctx = setup(&env);

    // One nonzero byte anywhere in the 32-byte digest is a real commitment, so
    // both the most and the least significant byte must be accepted.
    let mut leading = [0u8; 32];
    leading[0] = 1;
    let mut trailing = [0u8; 32];
    trailing[31] = 1;

    for bytes in [leading, trailing] {
        let hash = BytesN::from_array(&env, &bytes);
        let service_id = ctx.registry.register_service(&ctx.provider, &RATE, &hash);

        let service = ctx.registry.get_service(&service_id);
        assert_eq!(service.endpoint_hash, hash);
    }
    assert_eq!(ctx.registry.service_count(), 2);
}

#[test]
fn test_deactivated_service_rejects_new_leases() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);

    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &10, &3_600),
        Err(Ok(Error::ServiceInactive))
    );

    // Reactivating restores leasing.
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &true);
    assert_eq!(
        ctx.registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600),
        1
    );
}

#[test]
fn test_set_service_active_is_provider_only() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let impostor = Address::generate(&env);

    assert_eq!(
        ctx.registry
            .try_set_service_active(&impostor, &service_id, &false),
        Err(Ok(Error::Unauthorized))
    );
}

/// Repeating the current status is an idempotent write, not an error: clients
/// retry after a timeout. Each call still publishes its own
/// `service_status_changed` — the duplicate event is intentional, because an
/// indexer that receives two records can order them by ledger and see that the
/// retry changed nothing, while a client gets confirmation its call landed.
#[test]
fn test_set_service_active_is_idempotent_and_announces_every_call() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let registry_id = ctx.registry_id();

    for attempt in 0..2 {
        ctx.registry
            .set_service_active(&ctx.provider, &service_id, &false);

        // Check the event before another contract call replaces the buffer.
        assert_single_event(
            &env,
            &registry_id,
            &ServiceStatusChanged {
                service_id,
                schema_version: EVENT_SCHEMA_VERSION,
                provider: ctx.provider.clone(),
                is_active: false,
            },
        );
        assert!(
            !ctx.registry.get_service(&service_id).is_active,
            "call {attempt} must leave the service inactive"
        );
    }
}

#[test]
fn test_retire_service_is_provider_only_and_idempotent_with_a_view_event() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let registry_id = ctx.registry_id();
    let event = ServiceRetired {
        service_id,
        schema_version: EVENT_SCHEMA_VERSION,
        provider: ctx.provider.clone(),
    };
    let impostor = Address::generate(&env);

    assert_eq!(
        ctx.registry.try_retire_service(&impostor, &service_id),
        Err(Ok(Error::Unauthorized))
    );
    ctx.registry.retire_service(&ctx.provider, &service_id);
    assert_single_event(&env, &registry_id, &event);
    assert!(ctx.registry.is_service_retired(&service_id));
    assert!(!ctx.registry.get_service(&service_id).is_active);

    // Retrying after a lost response is safe and confirms the one-way state.
    ctx.registry.retire_service(&ctx.provider, &service_id);
    assert_single_event(&env, &registry_id, &event);
    assert!(ctx.registry.is_service_retired(&service_id));
}

#[test]
fn test_retired_service_rejects_all_configuration_and_new_leases() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    ctx.registry.retire_service(&ctx.provider, &service_id);

    assert_eq!(
        ctx.registry
            .try_set_service_active(&ctx.provider, &service_id, &true),
        Err(Ok(Error::ServiceRetired))
    );
    assert_eq!(
        ctx.registry
            .try_set_service_active(&ctx.provider, &service_id, &false),
        Err(Ok(Error::ServiceRetired))
    );
    assert_eq!(
        ctx.registry
            .try_update_service(&ctx.provider, &service_id, &RATE, &endpoint_hash(&env)),
        Err(Ok(Error::ServiceRetired))
    );
    assert_eq!(
        ctx.registry
            .try_set_service_attestor(&ctx.provider, &service_id, &None),
        Err(Ok(Error::ServiceRetired))
    );
    assert_eq!(
        ctx.registry
            .try_set_service_attestors(&ctx.provider, &service_id, &None),
        Err(Ok(Error::ServiceRetired))
    );
    assert_eq!(
        ctx.registry
            .try_set_service_limits(&ctx.provider, &service_id, &20, &3_600),
        Err(Ok(Error::ServiceRetired))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &10, &3_600),
        Err(Ok(Error::ServiceRetired))
    );
    assert_eq!(ctx.registry.lease_count(), 0);
}

#[test]
fn test_retirement_preserves_every_existing_lease_lifecycle() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let settled = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let challenged = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let finalized = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let cancelled = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let revoked = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    ctx.registry.retire_service(&ctx.provider, &service_id);
    ctx.registry.settle_lease(&ctx.provider, &settled, &10);
    ctx.registry.request_early_cancel(&ctx.consumer, &cancelled);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &cancelled, &4);
    assert!(ctx.registry.get_lease(&cancelled).settled);

    env.ledger().set_timestamp(1_100);
    ctx.registry.settle_lease(&ctx.provider, &challenged, &5);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &challenged, &evidence_hash(&env));
    assert_eq!(
        ctx.registry.get_settlement(&challenged).state,
        SettlementState::Challenged
    );

    ctx.registry.settle_lease(&ctx.provider, &finalized, &10);
    finalize_after_challenge_window(&env, &ctx, &finalized);
    assert_eq!(
        ctx.registry.get_settlement(&finalized).state,
        SettlementState::Finalized
    );

    let expiry = ctx.registry.get_lease(&revoked).expires_at;
    env.ledger().set_timestamp(expiry + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &revoked);
    assert_eq!(
        ctx.registry.get_lease_bundle(&revoked).status,
        LeaseStatus::Revoked
    );
}

#[test]
fn test_update_service_is_provider_only() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let impostor = Address::generate(&env);

    assert_eq!(
        ctx.registry
            .try_update_service(&impostor, &service_id, &100, &endpoint_hash(&env)),
        Err(Ok(Error::Unauthorized))
    );
}

#[test]
fn test_update_service_rejects_non_positive_rate() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry
            .try_update_service(&ctx.provider, &service_id, &0, &endpoint_hash(&env)),
        Err(Ok(Error::InvalidRate))
    );
    assert_eq!(
        ctx.registry
            .try_update_service(&ctx.provider, &service_id, &-1, &endpoint_hash(&env)),
        Err(Ok(Error::InvalidRate))
    );
    assert_eq!(ctx.registry.get_service(&service_id).rate_per_call, RATE);
}

#[test]
fn test_update_service_preserves_existing_lease_rate() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Update the rate to a new value.
    ctx.registry
        .update_service(&ctx.provider, &service_id, &200, &endpoint_hash(&env));

    // The existing lease still uses the old rate.
    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(
        lease.locked_deposit,
        RATE * 10,
        "existing lease keeps old rate"
    );

    // A new lease uses the new rate.
    let new_lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_lease = ctx.registry.get_lease(&new_lease_id);
    assert_eq!(
        new_lease.locked_deposit,
        200 * 10,
        "new lease uses new rate"
    );
}

#[test]
fn test_update_service_rejects_unknown_service() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry
            .try_update_service(&ctx.provider, &404, &250, &endpoint_hash(&env)),
        Err(Ok(Error::ServiceNotFound))
    );
}

#[test]
fn test_update_service_rejects_rate_above_max() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry.try_update_service(
            &ctx.provider,
            &service_id,
            &(MAX_RATE_PER_CALL + 1),
            &endpoint_hash(&env),
        ),
        Err(Ok(Error::RateTooHigh))
    );
    assert_eq!(ctx.registry.get_service(&service_id).rate_per_call, RATE);
}

#[test]
fn test_update_service_does_not_change_existing_lease_payout() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Raise the rate after the lease was funded.
    ctx.registry
        .update_service(&ctx.provider, &service_id, &250, &endpoint_hash(&env));

    // Settlement must use the original agreed rate, not the new one.
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &4);
    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.payout, RATE * 4);
    assert_eq!(settlement.refund, RATE * 6);

    finalize_after_challenge_window(&env, &ctx, &lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 6
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_update_service_updates_rate_and_endpoint() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // Update both rate and endpoint hash.
    ctx.registry
        .update_service(&ctx.provider, &service_id, &150, &endpoint_hash(&env));

    let service = ctx.registry.get_service(&service_id);
    assert_eq!(service.rate_per_call, 150, "rate was updated");
    assert_eq!(
        service.endpoint_hash,
        endpoint_hash(&env),
        "endpoint_hash was updated"
    );
}

#[test]
fn test_update_service_emits_event() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    ctx.registry
        .update_service(&ctx.provider, &service_id, &200, &endpoint_hash(&env));

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceRateUpdated {
            schema_version: EVENT_SCHEMA_VERSION,
            service_id,
            provider: ctx.provider.clone(),
            rate_per_call: 200,
            endpoint_hash: endpoint_hash(&env),
        },
    );
}

// ---------------------------------------------------------------------------
// Lease creation
// ---------------------------------------------------------------------------

#[test]
fn test_create_lease_locks_deposit_and_records_terms() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert_eq!(lease_id, 1);
    assert_eq!(ctx.registry.lease_count(), 1);

    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.lease_id, lease_id);
    assert_eq!(lease.service_id, service_id);
    assert_eq!(lease.consumer, ctx.consumer);
    assert_eq!(lease.allocated_calls, 10);
    assert_eq!(lease.used_calls, 0);
    assert_eq!(lease.created_at, 1_000);
    assert_eq!(lease.expires_at, 1_000 + 3_600);
    assert_eq!(lease.expires_at, lease.created_at + 3_600);
    assert_eq!(lease.locked_deposit, RATE * 10);
    assert!(!lease.settled);

    // Deposit moved from consumer into escrow.
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 10);
    assert_eq!(ctx.registry.locked_balance(&lease_id), RATE * 10);
}

/// `u32::MAX` is the largest allotment a lease can record, so it is the worst
/// case for the `requested_calls as i128` cast in `create_lease`: the deposit
/// must be the exact full product, not a truncated or saturated one.
#[test]
fn test_lease_with_u32_max_calls_escrows_and_settles_exactly() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let calls = u32::MAX;
    let deposit = i128::from(calls);
    let service_id = ctx
        .registry
        .register_service(&ctx.provider, &1, &endpoint_hash(&env));

    // The default funding cannot cover the largest legal lease.
    ctx.token.mint(&ctx.consumer, &deposit);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &calls, &3_600);

    // Stored terms are exact: the allotment keeps all 32 bits and the deposit
    // is `rate * calls` with no wraparound.
    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.allocated_calls, calls);
    assert_eq!(lease.locked_deposit, deposit);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), calls);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), deposit);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);

    // A full-allotment settlement is allowed before expiry. It must pay the
    // deposit in full and refund exactly zero, leaving nothing dusted in escrow.
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &calls);
    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.payout, deposit);
    assert_eq!(settlement.refund, 0);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    assert_eq!(ctx.token.balance(&ctx.provider), deposit);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

/// A failed escrow transfer must roll back the lease counter and storage (#34).
#[test]
fn test_failed_create_lease_rolls_back_counter_and_reuses_id() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);

    // Drain the consumer *after* setup so the registry reaches the token
    // transfer after allocating the lease id and writing the lease.
    ctx.token.transfer(&ctx.consumer, &ctx.admin, &FUNDING);
    assert_eq!(ctx.token.balance(&ctx.consumer), 0);
    assert_eq!(ctx.registry.lease_count(), 0);

    let failed = ctx
        .registry
        .try_create_lease(&ctx.consumer, &service_id, &1, &3_600);
    assert!(failed.is_err(), "an unfunded escrow transfer must fail");
    assert_eq!(ctx.registry.lease_count(), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    // Re-fund the consumer and prove the reverted attempt did not consume id 1.
    ctx.token.mint(&ctx.consumer, &FUNDING);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);
    assert_eq!(lease_id, 1);
    assert_eq!(ctx.registry.lease_count(), 1);
    assert_eq!(ctx.registry.get_lease(&lease_id).lease_id, 1);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE);
}

#[test]
fn test_created_at_is_stable_across_later_reads() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Reading later must report the creation time, not the read time.
    env.ledger().set_timestamp(5_000);
    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.created_at, 1_000);
    assert_eq!(lease.expires_at, 4_600);
}

#[test]
fn test_lease_written_before_created_at_still_reads_and_settles() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Rewrite the entry in the pre-`created_at` shape, as a deployment upgraded
    // from an earlier release would still be holding it.
    let stored = ctx.registry.get_lease(&lease_id);
    let registry_id = ctx.registry_id();
    env.as_contract(&registry_id, || {
        crate::storage::save_legacy_lease_for_test(&env, &stored);
    });

    // It still decodes, with the unrecoverable creation time reported as 0.
    let legacy = ctx.registry.get_lease(&lease_id);
    assert_eq!(legacy.created_at, 0);
    assert_eq!(legacy.lease_id, stored.lease_id);
    assert_eq!(legacy.expires_at, stored.expires_at);
    assert_eq!(legacy.allocated_calls, 10);
    assert_eq!(legacy.locked_deposit, RATE * 10);
    assert!(!legacy.settled);

    // And escrow is still releasable: an upgrade must never strand funds.
    env.ledger().set_timestamp(10_000);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &4);
    // Settlement only proposes a payout; the funds leave escrow once the
    // challenge window has closed.
    env.ledger().set_timestamp(10_000 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&lease_id);

    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 6
    );

    // Saving rewrites the entry in the current shape, still unknown creation time.
    let settled = ctx.registry.get_lease(&lease_id);
    assert!(settled.settled);
    assert_eq!(settled.used_calls, 4);
    assert_eq!(settled.created_at, 0);
}

#[test]
fn test_reference_hash_round_trips_and_is_emitted() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let reference = BytesN::from_array(&env, &[7u8; 32]);

    let lease_id = ctx.registry.create_lease_with_reference(
        &ctx.consumer,
        &service_id,
        &10,
        &3_600,
        &reference,
    );

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCreated {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            service_id,
            consumer: ctx.consumer.clone(),
            allocated_calls: 10,
            expires_at: 4_600,
            locked_deposit: RATE * 10,
            rate_per_call: RATE,
            reference_hash: reference.clone(),
        },
    );
    assert_eq!(ctx.registry.get_lease(&lease_id).reference_hash, reference);

    // The plain entry point reports the all-zero absent value.
    let plain_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    assert_eq!(
        ctx.registry.get_lease(&plain_id).reference_hash,
        BytesN::from_array(&env, &[0u8; 32])
    );
}

#[test]
fn test_delegate_can_create_lease_for_with_reference() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let delegate = Address::generate(&env);
    let reference = BytesN::from_array(&env, &[9u8; 32]);

    let lease_id = ctx.registry.create_lease_for_with_reference(
        &delegate,
        &ctx.consumer,
        &service_id,
        &10,
        &3_600,
        &reference,
    );

    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.consumer, ctx.consumer);
    assert_eq!(lease.reference_hash, reference);
    assert_eq!(ctx.token.balance(&delegate), 0);
}

#[test]
fn test_lease_written_before_reference_hash_reads_zero_reference() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Rewrite in both pre-reference shapes: with and without `created_at`.
    let stored = ctx.registry.get_lease(&lease_id);
    let registry_id = ctx.registry_id();
    env.as_contract(&registry_id, || {
        crate::storage::save_pre_reference_lease_for_test(&env, &stored);
    });
    let legacy = ctx.registry.get_lease(&lease_id);
    assert_eq!(legacy.created_at, 1_000);
    assert_eq!(legacy.reference_hash, BytesN::from_array(&env, &[0u8; 32]));

    env.as_contract(&registry_id, || {
        crate::storage::save_legacy_lease_for_test(&env, &stored);
    });
    let oldest = ctx.registry.get_lease(&lease_id);
    assert_eq!(oldest.created_at, 0);
    assert_eq!(oldest.reference_hash, BytesN::from_array(&env, &[0u8; 32]));
}

#[test]
fn test_fee_on_transfer_deposit_is_rejected_atomically() {
    let env = Env::default();
    let (ctx, service_id) = setup_hostile(&env);
    ctx.token.set_fee_bps(&1_000);

    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &10, &3_600),
        Err(Ok(Error::InvalidTokenBehavior))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.registry.lease_count(), 0);
}

#[test]
fn test_fee_on_transfer_payout_is_rejected_atomically() {
    let env = Env::default();
    let (ctx, service_id) = setup_hostile(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    ctx.token.set_fee_bps(&1_000);

    env.ledger()
        .set_timestamp(ctx.registry.get_settlement(&lease_id).challengeable_until);
    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::InvalidTokenBehavior))
    );

    // The failed transaction reverted every write and token movement.
    assert_eq!(
        ctx.registry.get_settlement(&lease_id).state,
        SettlementState::Pending
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
}

#[test]
fn test_fee_on_transfer_refund_is_rejected_atomically() {
    let env = Env::default();
    let (ctx, service_id) = setup_hostile(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &0);
    ctx.token.set_fee_bps(&1_000);

    env.ledger()
        .set_timestamp(ctx.registry.get_settlement(&lease_id).challengeable_until);
    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::InvalidTokenBehavior))
    );

    assert_eq!(
        ctx.registry.get_settlement(&lease_id).state,
        SettlementState::Pending
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
}

#[test]
fn test_fee_on_transfer_revocation_refund_is_rejected_atomically() {
    let env = Env::default();
    let (ctx, service_id) = setup_hostile(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.token.set_fee_bps(&1_000);

    env.ledger().set_timestamp(4_600 + GRACE + 1);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::InvalidTokenBehavior))
    );

    assert!(!ctx.registry.get_lease(&lease_id).settled);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
}

#[test]
fn test_calculate_protocol_fee_boundaries() {
    use crate::calculate_protocol_fee as fee;

    assert_eq!(fee(0, MAX_PROTOCOL_FEE_BPS), Ok(0));
    assert_eq!(fee(i128::MAX, 0), Ok(0));
    for (earned, expected) in [
        (9_999, 0),
        (10_000, 1),
        (10_001, 1),
        (19_999, 1),
        (20_000, 2),
    ] {
        assert_eq!(fee(earned, 1), Ok(expected));
    }
    assert_eq!(fee(9, MAX_PROTOCOL_FEE_BPS), Ok(0));
    assert_eq!(fee(10, MAX_PROTOCOL_FEE_BPS), Ok(1));
    assert_eq!(fee(10_000, MAX_PROTOCOL_FEE_BPS), Ok(1_000));
    assert_eq!(fee(1, MAX_PROTOCOL_FEE_BPS + 1), Err(Error::FeeTooHigh));
    assert_eq!(fee(-1, 1), Err(Error::Overflow));
    assert_eq!(fee(i128::MIN, 0), Err(Error::Overflow));
}

#[test]
fn test_calculate_protocol_fee_matches_wide_integer_floor() {
    let env = Env::default();
    let denominator = soroban_sdk::U256::from_u128(&env, 10_000);
    // Include products that overflow i128 but fit in a 256-bit reference
    // integer; the oracle multiplies directly instead of splitting the amount.
    for earned in [
        0,
        1,
        9,
        10,
        99,
        9_999,
        10_000,
        10_001,
        123_456_789,
        i128::MAX / 2,
        i128::MAX - 10_001,
        i128::MAX - 1,
        i128::MAX,
    ] {
        for bps in [0, 1, 2, 17, 250, 999, 1_000] {
            let expected = soroban_sdk::U256::from_u128(&env, earned as u128)
                .mul(&soroban_sdk::U256::from_u128(&env, bps as u128))
                .div(&denominator)
                .to_u128()
                .unwrap();
            assert_eq!(
                crate::calculate_protocol_fee(earned, bps),
                Ok(i128::try_from(expected).unwrap()),
                "{earned}, {bps}"
            );
        }
    }
    for i in 0..=1000i128 {
        let earned = i * i * 97 + i;
        let bps = (i % 1001) as u32;
        assert_eq!(
            crate::calculate_protocol_fee(earned, bps),
            Ok(earned * i128::from(bps) / 10_000)
        );
    }
}

#[test]
fn test_protocol_fee_splits_the_provider_payout() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);

    // 25% of the 600 earned is withheld; the unused 400 stays the consumer's.
    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.payout, 585);
    assert_eq!(settlement.refund, 400);

    // Finalize directly so the emitted event is still the latest invocation.
    env.ledger().set_timestamp(settlement.challengeable_until);
    ctx.registry.finalize_settlement(&lease_id);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 6,
            payout: 585,
            protocol_fee: 15,
            refund: 400,
        },
    );

    assert_eq!(ctx.token.balance(&ctx.provider), 585);
    assert_eq!(ctx.token.balance(&recipient), 15);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - 600);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_protocol_fee_is_capped_at_ten_percent() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &MAX_PROTOCOL_FEE_BPS, &Some(recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    assert_eq!(ctx.token.balance(&ctx.provider), 540);
    assert_eq!(ctx.token.balance(&recipient), 60);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - 600);
}

#[test]
fn test_protocol_fee_rounds_down_to_zero() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = ctx
        .registry
        .register_service(&ctx.provider, &1, &endpoint_hash(&env));
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &MAX_PROTOCOL_FEE_BPS, &Some(recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);
    env.ledger().set_timestamp(1_000);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &1);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    assert_eq!(ctx.token.balance(&ctx.provider), 1);
    assert_eq!(ctx.token.balance(&recipient), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - 1);
}

#[test]
fn test_set_protocol_fee_rejects_invalid_configuration() {
    let env = Env::default();
    let ctx = setup(&env);
    let recipient = Address::generate(&env);

    assert_eq!(
        ctx.registry.try_set_protocol_fee(
            &ctx.admin,
            &(MAX_PROTOCOL_FEE_BPS + 1),
            &Some(recipient.clone())
        ),
        Err(Ok(Error::FeeTooHigh))
    );
    assert_eq!(
        ctx.registry.try_set_protocol_fee(&ctx.admin, &1, &None),
        Err(Ok(Error::FeeRecipientNotSet))
    );
    assert_eq!(
        ctx.registry
            .try_set_protocol_fee(&ctx.admin, &1, &Some(ctx.registry_id())),
        Err(Ok(Error::InvalidFeeRecipient))
    );

    let impostor = Address::generate(&env);
    assert_eq!(
        ctx.registry
            .try_set_protocol_fee(&impostor, &1, &Some(recipient)),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.get_protocol_fee(), (0, None));
}

#[test]
fn test_set_protocol_fee_emits_event_and_can_be_cleared() {
    let env = Env::default();
    let ctx = setup(&env);
    let recipient = Address::generate(&env);

    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(recipient.clone()));
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ProtocolFeeSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            fee_bps: 250,
            fee_recipient: Some(recipient.clone()),
        },
    );
    assert_eq!(
        ctx.registry.get_protocol_fee(),
        (250, Some(recipient.clone()))
    );

    ctx.registry.set_protocol_fee(&ctx.admin, &0, &None);
    assert_eq!(ctx.registry.get_protocol_fee(), (0, None));
}

#[test]
fn test_protocol_fee_is_locked_when_settlement_is_proposed() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let first_recipient = Address::generate(&env);
    let second_recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(first_recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);

    ctx.registry.set_protocol_fee(
        &ctx.admin,
        &MAX_PROTOCOL_FEE_BPS,
        &Some(second_recipient.clone()),
    );
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    assert_eq!(ctx.token.balance(&ctx.provider), 585);
    assert_eq!(ctx.token.balance(&first_recipient), 15);
    assert_eq!(ctx.token.balance(&second_recipient), 0);
}

#[test]
fn test_protocol_fee_change_after_proposal_keeps_locked_fee_and_applies_to_new_settlements() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let first_recipient = Address::generate(&env);
    let second_recipient = Address::generate(&env);
    env.ledger().set_timestamp(1_000);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(first_recipient.clone()));

    // Settlement A is proposed under 250 bps to the first recipient.
    let first_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &first_lease, &6);

    // Move to 1000 bps and a different recipient before A is finalized.
    ctx.registry.set_protocol_fee(
        &ctx.admin,
        &MAX_PROTOCOL_FEE_BPS,
        &Some(second_recipient.clone()),
    );
    finalize_after_challenge_window(&env, &ctx, &first_lease);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id: first_lease,
            provider: ctx.provider.clone(),
            verified_calls: 6,
            payout: 585,
            protocol_fee: 15,
            refund: 400,
        },
    );

    // A still pays the fee locked at proposal time and announces that amount.
    assert_eq!(ctx.token.balance(&ctx.provider), 585);
    assert_eq!(ctx.token.balance(&first_recipient), 15);
    assert_eq!(ctx.token.balance(&second_recipient), 0);

    // A settlement proposed after the change uses configuration B instead.
    let second_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601 + 3_600);
    ctx.registry.settle_lease(&ctx.provider, &second_lease, &4);
    finalize_after_challenge_window(&env, &ctx, &second_lease);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id: second_lease,
            provider: ctx.provider.clone(),
            verified_calls: 4,
            payout: 360,
            protocol_fee: 40,
            refund: 600,
        },
    );

    // Earned 400: 40 goes to the new recipient at 1000 bps, 360 to the provider.
    assert_eq!(ctx.token.balance(&ctx.provider), 585 + 360);
    assert_eq!(ctx.token.balance(&first_recipient), 15);
    assert_eq!(ctx.token.balance(&second_recipient), 40);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - 1_000 - 1_000 + 400 + 600
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_fee_recipient_change_after_proposal_keeps_locked_recipient() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let first_recipient = Address::generate(&env);
    let second_recipient = Address::generate(&env);
    env.ledger().set_timestamp(1_000);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(first_recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);

    // Only the recipient changes; the rate stays at 250 bps.
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(second_recipient.clone()));
    finalize_after_challenge_window(&env, &ctx, &lease_id);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 6,
            payout: 585,
            protocol_fee: 15,
            refund: 400,
        },
    );

    assert_eq!(ctx.token.balance(&ctx.provider), 585);
    assert_eq!(ctx.token.balance(&first_recipient), 15);
    assert_eq!(ctx.token.balance(&second_recipient), 0);
}

#[test]
fn test_revoked_lease_pays_no_protocol_fee() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &MAX_PROTOCOL_FEE_BPS, &Some(recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_600 + GRACE + 1);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&recipient), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_upheld_challenge_refunds_the_withheld_fee() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    ctx.registry.challenge_settlement(
        &ctx.consumer,
        &lease_id,
        &BytesN::from_array(&env, &[9u8; 32]),
    );
    ctx.registry.resolve_challenge(&ctx.admin, &lease_id, &true);

    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&recipient), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.payout, 0);
    assert_eq!(settlement.refund, RATE * 10);
    assert_eq!(settlement.state, SettlementState::Finalized);
}

#[test]
fn test_rejected_challenge_pays_the_locked_fee() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(recipient.clone()));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    ctx.registry.challenge_settlement(
        &ctx.consumer,
        &lease_id,
        &BytesN::from_array(&env, &[9u8; 32]),
    );
    ctx.registry
        .resolve_challenge(&ctx.admin, &lease_id, &false);

    assert_eq!(ctx.token.balance(&ctx.provider), 585);
    assert_eq!(ctx.token.balance(&recipient), 15);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - 600);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_create_lease_rejects_zero_calls() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &0, &3_600),
        Err(Ok(Error::InvalidCalls))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

/// Zero is a valid ledger timestamp, not an uninitialized expiry (#38).
#[test]
fn test_create_lease_at_timestamp_zero_is_active_until_expiry() {
    let env = Env::default();
    env.ledger().set_timestamp(0);
    let (ctx, service_id) = setup_with_service(&env);
    let duration_secs = 3_600;
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &duration_secs);

    assert_eq!(env.ledger().timestamp(), 0);
    assert_eq!(ctx.registry.get_lease(&lease_id).expires_at, duration_secs);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Active);
    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &4),
        Err(Ok(Error::LeaseNotSettleable))
    );
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Active);
    assert_eq!(ctx.registry.lease_count(), 1);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
}

#[test]
fn test_create_lease_rejects_zero_duration() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &10, &0),
        Err(Ok(Error::InvalidDuration))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

#[test]
fn test_create_lease_rejects_unknown_service() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &999, &10, &3_600),
        Err(Ok(Error::ServiceNotFound))
    );
}

#[test]
fn test_create_lease_requires_configured_token() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let provider = Address::generate(&env);
    let consumer = Address::generate(&env);

    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);
    registry.init(&admin);
    // Note: no set_token call.

    let service_id = registry.register_service(&provider, &RATE, &endpoint_hash(&env));
    let leases_before = registry.lease_count();

    assert_eq!(
        registry.try_create_lease(&consumer, &service_id, &10, &3_600),
        Err(Ok(Error::TokenNotSet))
    );

    // The token lookup runs before the lease id is allocated, so the failed
    // call must not consume an id, bump the counter, or leave a readable
    // draft lease behind.
    assert_eq!(registry.lease_count(), leases_before);
    assert_eq!(
        registry.try_get_lease(&(leases_before + 1)),
        Err(Ok(Error::LeaseNotFound))
    );
}

// ---------------------------------------------------------------------------
// Quote view
// ---------------------------------------------------------------------------

#[test]
fn test_quote_lease_predicts_the_lease_it_mints() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let quote = ctx.registry.quote_lease(&service_id, &500, &3_600);
    assert_eq!(quote.locked_deposit, RATE * 500);
    assert_eq!(quote.expires_at, 1_000 + 3_600);

    // The quote must not drift from what the lease actually records.
    let lease = ctx.registry.get_lease(&ctx.registry.create_lease(
        &ctx.consumer,
        &service_id,
        &500,
        &3_600,
    ));
    assert_eq!(quote.locked_deposit, lease.locked_deposit);
    assert_eq!(quote.expires_at, lease.expires_at);
}

#[test]
fn test_quote_lease_changes_nothing() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let consumer_before = ctx.token.balance(&ctx.consumer);

    ctx.registry.quote_lease(&service_id, &500, &3_600);

    assert_eq!(ctx.token.balance(&ctx.consumer), consumer_before);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.registry.lease_count(), 0);
    // `events().all()` reports the invocation just completed, which is the
    // quote itself: a view must emit no Soroban event.
    assert!(env.events().all().events().is_empty());
}

#[test]
fn test_quote_lease_rejects_a_paused_service() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);

    assert_eq!(
        ctx.registry.try_quote_lease(&service_id, &10, &3_600),
        Err(Ok(Error::ServiceInactive))
    );
}

#[test]
fn test_quote_lease_reports_the_same_errors_as_create_lease() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);

    // (service, calls, duration, expected) — every rejection that
    // `create_lease` reaches before it touches a token balance.
    let cases = [
        (service_id, 0, 3_600, Error::InvalidCalls),
        (service_id, 10, 0, Error::InvalidDuration),
        (
            service_id,
            10,
            MAX_LEASE_DURATION_SECS + 1,
            Error::DurationTooLong,
        ),
        (service_id, 10, 3_600, Error::ServiceInactive),
        (999, 10, 3_600, Error::ServiceNotFound),
    ];

    for (id, calls, duration, expected) in cases {
        assert_eq!(
            ctx.registry.try_quote_lease(&id, &calls, &duration),
            Err(Ok(expected)),
            "quote_lease(service {id}, {calls} calls, {duration}s)"
        );
        assert_eq!(
            ctx.registry
                .try_create_lease(&ctx.consumer, &id, &calls, &duration),
            Err(Ok(expected)),
            "create_lease(service {id}, {calls} calls, {duration}s)"
        );
    }
}

#[test]
fn test_quote_lease_overflow_survives_the_rate_bound() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    // The rate this test used to reach `Overflow` through — one that overflows
    // `i128` at two calls — can no longer be listed at all. `MAX_RATE_PER_CALL`
    // stops it at registration with a code a client can act on.
    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &i128::MAX, &endpoint_hash(&env)),
        Err(Ok(Error::RateTooHigh))
    );

    // `Overflow` is still reachable, and `quote_lease` still reports exactly
    // what `create_lease` would: a legal deposit whose expiry leaves `u64`.
    let service_id = register_service_at(&env, &ctx, MAX_LEASE_DEPOSIT / 2);
    env.ledger().set_timestamp(u64::MAX);
    assert_eq!(
        ctx.registry.try_quote_lease(&service_id, &2, &3_600),
        Err(Ok(Error::Overflow))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &2, &3_600),
        Err(Ok(Error::Overflow))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

#[test]
fn test_quote_lease_rejects_a_deposit_over_the_cap() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    // Two calls at this rate fit `i128` and still clear `MAX_LEASE_DEPOSIT`, so
    // the rejection must be `DepositTooLarge` and never `Overflow`.
    let rate = MAX_LEASE_DEPOSIT / 2 + 1;
    let service_id = ctx
        .registry
        .register_service(&ctx.provider, &rate, &endpoint_hash(&env));

    assert_eq!(
        ctx.registry.try_quote_lease(&service_id, &2, &3_600),
        Err(Ok(Error::DepositTooLarge))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &2, &3_600),
        Err(Ok(Error::DepositTooLarge))
    );

    // The cap is the only money check a view can make: `cap - 1` is quotable
    // even though this consumer could not fund it, because the registry never
    // reads the caller's balance.
    let boundary = ctx.registry.register_service(
        &ctx.provider,
        &(MAX_LEASE_DEPOSIT - 1),
        &endpoint_hash(&env),
    );
    let quote = ctx.registry.quote_lease(&boundary, &1, &3_600);
    assert_eq!(quote.locked_deposit, MAX_LEASE_DEPOSIT - 1);
}

#[test]
fn test_quote_lease_rejects_an_overflowing_expiry() {
    let env = Env::default();
    env.ledger().set_timestamp(u64::MAX);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry.try_quote_lease(&service_id, &10, &1),
        Err(Ok(Error::Overflow))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &10, &1),
        Err(Ok(Error::Overflow))
    );
}

#[test]
fn test_quote_lease_requires_configured_token() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let provider = Address::generate(&env);

    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);
    registry.init(&admin);
    // Note: no set_token call, same as test_create_lease_requires_configured_token.

    let service_id = registry.register_service(&provider, &RATE, &endpoint_hash(&env));

    assert_eq!(
        registry.try_quote_lease(&service_id, &10, &3_600),
        Err(Ok(Error::TokenNotSet))
    );
}

// ---------------------------------------------------------------------------
// Provider service index
// ---------------------------------------------------------------------------

/// Read the TTL of one of the registry's persistent entries.
fn persistent_ttl(env: &Env, registry: &Address, key: &DataKey) -> u32 {
    env.as_contract(registry, || env.storage().persistent().get_ttl(key))
}

/// Rewrite a service's owner through `save_service`, the path a future
/// `transfer_service` entry point would have to use.
fn reassign_service(env: &Env, registry: &Address, service_id: u64, to: &Address) {
    env.as_contract(registry, || {
        let mut service: Service = env
            .storage()
            .persistent()
            .get(&DataKey::Service(service_id))
            .unwrap();
        service.provider = to.clone();
        crate::storage::save_service(env, &service);
    });
}

#[test]
fn test_services_for_provider_lists_in_registration_order() {
    let env = Env::default();
    let ctx = setup(&env);

    let first = register_default_service(&env, &ctx);
    let second = register_default_service(&env, &ctx);
    let third = register_default_service(&env, &ctx);

    let page = ctx.registry.services_for_provider(&ctx.provider, &0, &10);
    assert_eq!(
        page.service_ids,
        Vec::from_slice(&env, &[first, second, third])
    );
    assert_eq!(page.next, 3);
    assert!(page.done);
}

#[test]
fn test_services_for_provider_pages_without_gaps_or_repeats() {
    let env = Env::default();
    let ctx = setup(&env);

    let mut all = [0u64; 5];
    for id in all.iter_mut() {
        *id = register_default_service(&env, &ctx);
    }

    let mut seen = Vec::new(&env);
    let mut after = 0u32;
    for _ in 0..5 {
        let page = ctx
            .registry
            .services_for_provider(&ctx.provider, &after, &2);
        for service_id in page.service_ids.iter() {
            seen.push_back(service_id);
        }
        after = page.next;
        if page.done {
            break;
        }
    }

    assert_eq!(seen, Vec::from_slice(&env, &all));
}

#[test]
fn test_services_for_provider_reports_page_bounds() {
    let env = Env::default();
    let ctx = setup(&env);
    for _ in 0..5 {
        register_default_service(&env, &ctx);
    }

    let first = ctx.registry.services_for_provider(&ctx.provider, &0, &2);
    assert_eq!(first.service_ids.len(), 2);
    assert_eq!(first.next, 2);
    assert!(!first.done);

    let middle = ctx
        .registry
        .services_for_provider(&ctx.provider, &first.next, &2);
    assert_eq!(middle.service_ids.len(), 2);
    assert_eq!(middle.next, 4);
    assert!(!middle.done);

    let last = ctx
        .registry
        .services_for_provider(&ctx.provider, &middle.next, &2);
    assert_eq!(last.service_ids.len(), 1);
    assert_eq!(last.next, 5);
    assert!(last.done);
}

#[test]
fn test_services_for_provider_cursors_past_the_end_are_done() {
    let env = Env::default();
    let ctx = setup(&env);
    register_default_service(&env, &ctx);

    // A cursor past the index yields nothing and is terminal, so a client that
    // re-reads with a stale cursor cannot loop forever.
    let page = ctx
        .registry
        .services_for_provider(&ctx.provider, &1_000, &10);
    assert!(page.service_ids.is_empty());
    assert_eq!(page.next, 1);
    assert!(page.done);
}

#[test]
fn test_services_for_provider_of_an_unknown_provider_is_an_empty_page() {
    let env = Env::default();
    let ctx = setup(&env);
    register_default_service(&env, &ctx);

    let stranger = Address::generate(&env);
    let page = ctx.registry.services_for_provider(&stranger, &0, &10);

    assert!(page.service_ids.is_empty());
    assert_eq!(page.next, 0);
    assert!(page.done);
}

#[test]
fn test_services_for_provider_never_leaks_another_providers_services() {
    let env = Env::default();
    let ctx = setup(&env);
    let other = Address::generate(&env);

    let mine_a = register_default_service(&env, &ctx);
    let their_id = ctx
        .registry
        .register_service(&other, &RATE, &endpoint_hash(&env));
    let mine_b = register_default_service(&env, &ctx);

    let mine = ctx.registry.services_for_provider(&ctx.provider, &0, &10);
    assert_eq!(mine.service_ids, Vec::from_slice(&env, &[mine_a, mine_b]));

    let theirs = ctx.registry.services_for_provider(&other, &0, &10);
    assert_eq!(theirs.service_ids, Vec::from_slice(&env, &[their_id]));
}

#[test]
fn test_services_for_provider_bounds_the_page_size() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // Zero would be a silent no-op and unbounded would read the whole index in
    // one transaction; both have to be explicit errors.
    assert_eq!(
        ctx.registry
            .try_services_for_provider(&ctx.provider, &0, &0),
        Err(Ok(Error::InvalidLimit))
    );
    assert_eq!(
        ctx.registry
            .try_services_for_provider(&ctx.provider, &0, &(MAX_PAGE_SIZE + 1)),
        Err(Ok(Error::InvalidLimit))
    );

    let max = ctx
        .registry
        .services_for_provider(&ctx.provider, &0, &MAX_PAGE_SIZE);
    assert_eq!(max.service_ids, Vec::from_slice(&env, &[service_id]));
}

#[test]
fn test_services_for_provider_drops_a_transferred_service_from_the_old_owner() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_owner = Address::generate(&env);

    let kept = register_default_service(&env, &ctx);
    let transferred = register_default_service(&env, &ctx);
    let last = register_default_service(&env, &ctx);

    reassign_service(&env, &ctx.registry_id(), transferred, &new_owner);

    // The stale id is still in the old owner's index; the read path is what
    // hides it, and `next` still counts the entry it consumed.
    let old = ctx.registry.services_for_provider(&ctx.provider, &0, &10);
    assert_eq!(old.service_ids, Vec::from_slice(&env, &[kept, last]));
    assert_eq!(old.next, 3);
    assert!(old.done);

    let new = ctx.registry.services_for_provider(&new_owner, &0, &10);
    assert_eq!(new.service_ids, Vec::from_slice(&env, &[transferred]));
    assert_eq!(new.next, 1);
    assert!(new.done);
}

#[test]
fn test_transferred_service_can_be_leased_by_its_new_owner() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_owner = Address::generate(&env);

    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    reassign_service(&env, &ctx.registry_id(), service_id, &new_owner);

    // Ownership lives on the record, so settlement follows the transfer even
    // though the old owner's index entry is now dead weight.
    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &10),
        Err(Ok(Error::Unauthorized))
    );
    ctx.registry.settle_lease(&new_owner, &lease_id, &10);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
}

#[test]
fn test_reregistering_a_service_does_not_duplicate_its_index_entry() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // Any entry point that re-saves an owned service must stay idempotent.
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &true);

    let page = ctx.registry.services_for_provider(&ctx.provider, &0, &10);
    assert_eq!(page.service_ids, Vec::from_slice(&env, &[service_id]));
    assert_eq!(page.next, 1);
}

#[test]
fn test_provider_index_entry_shares_the_service_rent_policy() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let service_key = DataKey::Service(service_id);
    let index_key = DataKey::ProviderServices(ctx.provider.clone());
    let at_write = persistent_ttl(&env, &ctx.registry_id(), &index_key);

    // Same constants as the record it points at, so neither can be evicted
    // while the other is still readable.
    assert_eq!(
        at_write,
        persistent_ttl(&env, &ctx.registry_id(), &service_key)
    );
    assert_eq!(at_write, LEDGER_BUMP_EXTEND);

    // Walk past the bump threshold without touching the registry: nothing on the
    // read-only path is allowed to revive the entry, so it has to arrive decayed.
    let now = env.ledger().sequence();
    env.ledger()
        .set_sequence_number(now + LEDGERS_PAST_BUMP_THRESHOLD);
    let decayed = persistent_ttl(&env, &ctx.registry_id(), &index_key);
    assert!(decayed < LEDGER_BUMP_THRESHOLD);

    // Listing is the read-only surface the module doc bills at zero rent, and that
    // includes the reader's own index entry: a page must not pay for anything.
    ctx.registry
        .services_for_provider(&ctx.provider, &0, &MAX_PAGE_SIZE);
    assert_eq!(
        persistent_ttl(&env, &ctx.registry_id(), &index_key),
        decayed
    );
}

#[test]
fn test_a_catalogue_write_revives_the_provider_index() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let index_key = DataKey::ProviderServices(ctx.provider.clone());

    let now = env.ledger().sequence();
    env.ledger()
        .set_sequence_number(now + LEDGERS_PAST_BUMP_THRESHOLD);
    assert!(persistent_ttl(&env, &ctx.registry_id(), &index_key) < LEDGER_BUMP_THRESHOLD);

    // Pausing appends no id — the service is already indexed — so this is the call
    // that fails if the extension lives inside the append guard. Without it, a
    // provider could only refresh its index by registering something new.
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);
    assert_eq!(
        persistent_ttl(&env, &ctx.registry_id(), &index_key),
        LEDGER_BUMP_EXTEND
    );
}

#[test]
fn test_services_for_provider_does_not_pay_the_listed_services_rent() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let service_key = DataKey::Service(service_id);
    let now = env.ledger().sequence();
    env.ledger()
        .set_sequence_number(now + LEDGERS_PAST_BUMP_THRESHOLD);
    let before = persistent_ttl(&env, &ctx.registry_id(), &service_key);
    assert!(before < LEDGER_BUMP_THRESHOLD);

    ctx.registry
        .services_for_provider(&ctx.provider, &0, &MAX_PAGE_SIZE);

    // Paging is a discovery read over somebody else's entries: the owner pays to
    // keep them alive, not whoever happens to list them.
    assert_eq!(
        persistent_ttl(&env, &ctx.registry_id(), &service_key),
        before
    );
}

#[test]
fn test_services_for_provider_is_a_view() {
    let env = Env::default();
    let ctx = setup(&env);
    register_default_service(&env, &ctx);

    let counter_before = ctx.registry.service_count();
    ctx.registry
        .services_for_provider(&ctx.provider, &0, &MAX_PAGE_SIZE);

    assert_eq!(ctx.registry.service_count(), counter_before);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert!(env.events().all().events().is_empty());
}

#[test]
fn test_leases_for_consumer_lists_in_order_and_follows_transfers() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);
    let second = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);
    let third = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);

    let first_page = ctx.registry.leases_for_consumer(&ctx.consumer, &0, &2);
    assert_eq!(
        first_page.lease_ids,
        Vec::from_slice(&env, &[first, second])
    );
    assert_eq!(first_page.next, 2);
    assert!(!first_page.done);
    let last_page = ctx
        .registry
        .leases_for_consumer(&ctx.consumer, &first_page.next, &2);
    assert_eq!(last_page.lease_ids, Vec::from_slice(&env, &[third]));
    assert_eq!(last_page.next, 3);
    assert!(last_page.done);

    let recipient = Address::generate(&env);
    ctx.registry
        .transfer_lease(&ctx.consumer, &second, &recipient);
    let former_owner = ctx.registry.leases_for_consumer(&ctx.consumer, &0, &10);
    assert_eq!(
        former_owner.lease_ids,
        Vec::from_slice(&env, &[first, third])
    );
    let new_owner = ctx.registry.leases_for_consumer(&recipient, &0, &10);
    assert_eq!(new_owner.lease_ids, Vec::from_slice(&env, &[second]));
}

#[test]
fn test_leases_for_consumer_handles_unknown_owners_and_bounds_pages() {
    let env = Env::default();
    let ctx = setup(&env);
    let stranger = Address::generate(&env);
    let empty = ctx.registry.leases_for_consumer(&stranger, &0, &10);
    assert!(empty.lease_ids.is_empty());
    assert_eq!(empty.next, 0);
    assert!(empty.done);

    assert_eq!(
        ctx.registry.try_leases_for_consumer(&ctx.consumer, &0, &0),
        Err(Ok(Error::InvalidLimit))
    );
    assert_eq!(
        ctx.registry
            .try_leases_for_consumer(&ctx.consumer, &0, &(MAX_PAGE_SIZE + 1)),
        Err(Ok(Error::InvalidLimit))
    );
}

#[test]
fn test_leases_for_consumer_does_not_extend_index_ttl() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);
    let index_key = DataKey::ConsumerLeases(ctx.consumer.clone());

    let now = env.ledger().sequence();
    env.ledger()
        .set_sequence_number(now + LEDGERS_PAST_BUMP_THRESHOLD);
    let before = persistent_ttl(&env, &ctx.registry_id(), &index_key);
    assert!(before < LEDGER_BUMP_THRESHOLD);

    ctx.registry
        .leases_for_consumer(&ctx.consumer, &0, &MAX_PAGE_SIZE);
    assert_eq!(persistent_ttl(&env, &ctx.registry_id(), &index_key), before);
}

#[test]
fn test_leases_for_provider_indexes_multiple_services_and_filters_other_providers() {
    let env = Env::default();
    let ctx = setup(&env);
    let second_service = register_default_service(&env, &ctx);
    let other = Address::generate(&env);
    let other_service = ctx
        .registry
        .register_service(&other, &RATE, &endpoint_hash(&env));

    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &second_service, &1, &3_600);
    let foreign = ctx
        .registry
        .create_lease(&ctx.consumer, &other_service, &1, &3_600);
    let second = ctx
        .registry
        .create_lease(&ctx.consumer, &second_service, &1, &3_600);

    let page = ctx.registry.leases_for_provider(&ctx.provider, &0, &10);
    assert_eq!(page.lease_ids, Vec::from_slice(&env, &[first, second]));
    assert_eq!(page.next, 2);
    assert!(page.done);

    let foreign_page = ctx.registry.leases_for_provider(&other, &0, &10);
    assert_eq!(foreign_page.lease_ids, Vec::from_slice(&env, &[foreign]));
}

#[test]
fn test_leases_for_provider_pages_and_skips_settled_entries() {
    let env = Env::default();
    let ctx = setup(&env);
    let first_service = register_default_service(&env, &ctx);
    let second_service = register_default_service(&env, &ctx);
    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &first_service, &1, &3_600);
    let settled = ctx
        .registry
        .create_lease(&ctx.consumer, &second_service, &1, &3_600);
    let third = ctx
        .registry
        .create_lease(&ctx.consumer, &first_service, &1, &3_600);

    env.as_contract(&ctx.registry_id(), || {
        let mut lease = crate::storage::get_lease(&env, settled).unwrap();
        lease.settled = true;
        crate::storage::save_lease(&env, &lease);
    });

    let first_page = ctx.registry.leases_for_provider(&ctx.provider, &0, &1);
    assert_eq!(first_page.lease_ids, Vec::from_slice(&env, &[first]));
    assert_eq!(first_page.next, 1);
    assert!(!first_page.done);

    let last_page = ctx
        .registry
        .leases_for_provider(&ctx.provider, &first_page.next, &2);
    assert_eq!(last_page.lease_ids, Vec::from_slice(&env, &[third]));
    assert_eq!(last_page.next, 3);
    assert!(last_page.done);
}

#[test]
fn test_leases_for_provider_bounds_page_size_and_does_not_extend_index_ttl() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);

    assert_eq!(
        ctx.registry.try_leases_for_provider(&ctx.provider, &0, &0),
        Err(Ok(Error::InvalidLimit))
    );
    assert_eq!(
        ctx.registry
            .try_leases_for_provider(&ctx.provider, &0, &(MAX_PAGE_SIZE + 1)),
        Err(Ok(Error::InvalidLimit))
    );

    let index_key = DataKey::ProviderLeases(ctx.provider.clone());
    let now = env.ledger().sequence();
    env.ledger()
        .set_sequence_number(now + LEDGERS_PAST_BUMP_THRESHOLD);
    let before = persistent_ttl(&env, &ctx.registry_id(), &index_key);
    assert!(before < LEDGER_BUMP_THRESHOLD);

    ctx.registry
        .leases_for_provider(&ctx.provider, &0, &MAX_PAGE_SIZE);
    assert_eq!(persistent_ttl(&env, &ctx.registry_id(), &index_key), before);
}

// ---------------------------------------------------------------------------
// Settlement
// ---------------------------------------------------------------------------

#[test]
fn test_full_usage_can_settle_before_expiry() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Not expired, but fully consumed -> settlement is allowed.
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);

    // Funds stay escrowed for the consumer's challenge window, then anyone may
    // finalize the proposal and release them.
    env.ledger().set_timestamp(1_000 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);

    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.used_calls, 10);
    assert!(lease.settled);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
}

#[test]
fn test_partial_settle_after_expiry_refunds_remainder() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Move past expiry (4_600) with a small buffer.
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);

    // Provider paid for 6 calls; consumer refunded the remaining 4.
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 4
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.used_calls, 6);
    assert!(lease.settled);
}

/// A zero-call settlement after expiry must refund the entire escrow (#36).
#[test]
fn test_zero_call_settlement_after_expiry_refunds_entire_deposit() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let deposit = RATE * 10;

    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - deposit);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), deposit);

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &0);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 0,
            payout: 0,
            protocol_fee: 0,
            refund: deposit,
        },
    );
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
    let lease = ctx.registry.get_lease(&lease_id);
    assert!(lease.settled);
    assert_eq!(lease.used_calls, 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_partial_settle_before_expiry_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &4),
        Err(Ok(Error::LeaseNotSettleable))
    );
    // Escrow is untouched.
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
}

#[test]
fn test_lease_cannot_be_settled_twice() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);

    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &10),
        Err(Ok(Error::LeaseAlreadySettled))
    );

    // The lease is committed at proposal time; the single payout happens when
    // the proposal is finalized, and it happens exactly once.
    env.ledger().set_timestamp(1_000 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);
    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::SettlementFinalized))
    );
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 10);
}

#[test]
fn test_only_owning_provider_can_settle() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    let impostor = Address::generate(&env);
    assert_eq!(
        ctx.registry.try_settle_lease(&impostor, &lease_id, &10),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.token.balance(&impostor), 0);
}

#[test]
fn test_provider_cannot_over_claim_calls() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &11),
        Err(Ok(Error::InvalidCalls))
    );
}

// ---------------------------------------------------------------------------
// Expired, unsettled reclamation
// ---------------------------------------------------------------------------

#[test]
fn test_expired_unsettled_lease_is_fully_reclaimed() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // Expiry is at 1_100; exactly at the end of the 24h grace window.
    env.ledger().set_timestamp(1_100 + GRACE);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Expired);

    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    // Full deposit returned; provider earns nothing.
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    let lease = ctx.registry.get_lease(&lease_id);
    assert!(lease.settled);
    // Revocation is its own terminal status, not a generic settlement.
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
    // The provider earned nothing, and `used_calls` reads that back.
    assert_eq!(lease.used_calls, 0);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
}

#[test]
fn test_revoke_before_expiry_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_050);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::LeaseNotExpired))
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
}

#[test]
fn test_revoke_during_grace_window_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // One second short of the grace window.
    env.ledger().set_timestamp(1_100 + GRACE - 1);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::RevokeWindowNotElapsed))
    );
}

/// The revoke window is inclusive of `expires_at + SETTLE_GRACE_PERIOD_SECS`:
/// one second earlier is rejected, and exactly on the boundary revocation
/// succeeds and refunds the whole `locked_deposit`.
#[test]
fn test_revoke_at_the_exact_grace_boundary_succeeds() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let deposit = RATE * 10;

    // `expires_at` is 1_100, so the first legal revoke timestamp is 1_100 + GRACE.
    env.ledger().set_timestamp(1_100 + GRACE - 1);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::RevokeWindowNotElapsed))
    );
    assert_eq!(ctx.registry.locked_balance(&lease_id), deposit);
    assert!(!ctx.registry.get_lease(&lease_id).settled);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    // Check the event before another contract call replaces the buffer.
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseRevoked {
            lease_id,
            schema_version: EVENT_SCHEMA_VERSION,
            consumer: ctx.consumer.clone(),
            refund: deposit,
        },
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
}

#[test]
fn test_only_consumer_can_revoke() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_100 + GRACE);
    let impostor = Address::generate(&env);
    assert_eq!(
        ctx.registry.try_revoke_expired_lease(&impostor, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
}

#[test]
fn test_provider_can_settle_within_grace_window() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // Provider settles late-but-in-time: expiry + 12h.
    env.ledger().set_timestamp(1_100 + GRACE / 2);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &3);

    // Consumer can no longer reclaim what was already settled.
    env.ledger().set_timestamp(1_100 + GRACE + 1);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::LeaseAlreadySettled))
    );

    // The proposal pays out once its challenge window has closed.
    env.ledger().set_timestamp(1_100 + GRACE / 2 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 3);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 7
    );
}

// ---------------------------------------------------------------------------
// Service settlement stats
// ---------------------------------------------------------------------------

#[test]
fn test_service_stats_start_at_zero_and_reject_unknown_service() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // A service nobody has settled yet reads as zero, not as missing.
    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats::zero()
    );
    assert_eq!(
        ctx.registry.try_service_stats(&999),
        Err(Ok(Error::ServiceNotFound))
    );
}

#[test]
fn test_service_stats_accumulate_settled_leases_calls_and_payouts() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // Fully consumed on the first lease...
    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.settle_lease(&ctx.provider, &first, &10);
    finalize_after_challenge_window(&env, &ctx, &first);

    // ...and a partial settlement after expiry on the second, so the counter
    // must record the calls the provider was paid for, not the allotment.
    let second = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &second, &4);
    finalize_after_challenge_window(&env, &ctx, &second);

    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 2,
            settled_calls: 14,
            total_payout: RATE * 14,
        }
    );
    // The aggregate equals what actually reached the provider.
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 14);
}

#[test]
fn test_service_stats_record_a_zero_call_settlement() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Past expiry, so a zero-call settlement is allowed: the provider refunds
    // the whole deposit and still counts as having settled the lease.
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &0);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 0,
            total_payout: 0,
        }
    );
}

#[test]
fn test_revoked_lease_does_not_count_toward_service_stats() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let settled = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.settle_lease(&ctx.provider, &settled, &10);
    finalize_after_challenge_window(&env, &ctx, &settled);

    // A second lease the provider never settles: the consumer reclaims it in
    // full after expiry plus the grace window.
    let revoked = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &7, &100);
    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &revoked);

    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 10,
            total_payout: RATE * 10,
        }
    );
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 10);
}

#[test]
fn test_mixed_batch_conserves_value_across_settle_revoke_and_active() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);

    // Three services with different prices, so the batch's leases have
    // different call counts and different per-call rates. Each service keeps
    // the rate its lease was priced at, so every deposit is exact.
    let settled_service = register_default_service(&env, &ctx);
    let revoked_service = ctx
        .registry
        .register_service(&ctx.provider, &250, &endpoint_hash(&env));
    let active_service = ctx
        .registry
        .register_service(&ctx.provider, &300, &endpoint_hash(&env));

    let settled_id = ctx
        .registry
        .create_lease(&ctx.consumer, &settled_service, &10, &100);
    let settled_deposit = RATE * 10;

    let revoked_id = ctx
        .registry
        .create_lease(&ctx.consumer, &revoked_service, &6, &100);
    let revoked_deposit = 250 * 6;

    let active_id = ctx
        .registry
        .create_lease(&ctx.consumer, &active_service, &4, &200_000);
    let active_deposit = 300 * 4;

    let total_deposits = settled_deposit + revoked_deposit + active_deposit;
    assert_eq!(ctx.token.balance(&ctx.registry_id()), total_deposits);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - total_deposits);

    // Settle the first in full: payout equals its deposit and nothing is
    // refunded.
    ctx.registry.settle_lease(&ctx.provider, &settled_id, &10);
    let payout = settled_deposit;
    // The payout is only counted once the challenge window closes and funds
    // actually leave escrow.
    finalize_after_challenge_window(&env, &ctx, &settled_id);

    // The second expires with the first; reclaim it once the provider's grace
    // window has elapsed.
    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &revoked_id);
    let refund = revoked_deposit;

    // The third has a long term and is still active at this ledger time.
    let active = ctx.registry.get_lease(&active_id);
    assert_eq!(ctx.registry.lease_status(&active_id), LeaseStatus::Active);
    assert_eq!(ctx.registry.remaining_calls(&active_id), 4);
    assert_eq!(ctx.registry.locked_balance(&active_id), active_deposit);

    // Payout plus refund equals every deposit released from escrow, and the
    // contract still holds exactly the active lease's escrow.
    assert_eq!(payout + refund, settled_deposit + revoked_deposit);
    assert_eq!(ctx.token.balance(&ctx.provider), payout);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - total_deposits + refund
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), active_deposit);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), active.locked_deposit);

    // The accounts we can observe add back up to the token's minted supply.
    assert_eq!(
        ctx.token.balance(&ctx.provider)
            + ctx.token.balance(&ctx.consumer)
            + ctx.token.balance(&ctx.registry_id()),
        FUNDING
    );

    // Only the settled lease contributed revenue; the revocation did not.
    assert_eq!(
        ctx.registry.service_stats(&settled_service),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 10,
            total_payout: payout,
        }
    );
    assert_eq!(ctx.registry.lease_status(&settled_id), LeaseStatus::Settled);
    assert_eq!(ctx.registry.lease_status(&revoked_id), LeaseStatus::Revoked);
    assert_eq!(ctx.registry.locked_balance(&settled_id), 0);
    assert_eq!(ctx.registry.locked_balance(&revoked_id), 0);
}

#[test]
fn test_approved_early_cancellation_counts_toward_service_stats() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &lease_id, &4);

    // The provider was paid for 4 served calls, so the cancellation is a
    // settlement of this service and the totals must show it; the 6 refunded
    // calls earned nothing and stay out of `settled_calls`.
    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 4,
            total_payout: RATE * 4,
        }
    );
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 4);
}

#[test]
fn test_service_stats_are_scoped_per_service() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let first_service = register_default_service(&env, &ctx);
    let second_service =
        ctx.registry
            .register_service(&ctx.provider, &(RATE * 2), &endpoint_hash(&env));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &first_service, &10, &3_600);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    assert_eq!(ctx.registry.service_stats(&first_service).settled_leases, 1);
    assert_eq!(
        ctx.registry.service_stats(&second_service),
        ServiceStats::zero()
    );
}

#[test]
fn test_rate_update_above_max_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // `register_service` is not the only writer of a published price: raising it
    // through `update_service` must hit the same bound, or a provider could
    // list a leasable rate and then move the service out of reach.
    assert_eq!(
        ctx.registry.try_update_service(
            &ctx.provider,
            &service_id,
            &(MAX_RATE_PER_CALL + 1),
            &endpoint_hash(&env)
        ),
        Err(Ok(Error::RateTooHigh))
    );
    assert_eq!(
        ctx.registry.get_service(&service_id).rate_per_call,
        RATE,
        "the rejected update must not have been stored"
    );

    // The ceiling itself still moves.
    ctx.registry.update_service(
        &ctx.provider,
        &service_id,
        &MAX_RATE_PER_CALL,
        &endpoint_hash(&env),
    );
    assert_eq!(
        ctx.registry.get_service(&service_id).rate_per_call,
        MAX_RATE_PER_CALL
    );
}

// ---------------------------------------------------------------------------
// Delegated lease creation
// ---------------------------------------------------------------------------

#[test]
fn test_delegate_can_create_lease_for_consumer() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let delegate = Address::generate(&env);

    let lease_id =
        ctx.registry
            .create_lease_for(&delegate, &ctx.consumer, &service_id, &10, &3_600);

    // `env.events().all()` only covers the *last* invocation, so snapshot the
    // creation's events before any read call overwrites them.
    let events = env.events().all();

    // The lease is the consumer's, and the consumer alone was debited.
    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.consumer, ctx.consumer);
    assert_eq!(lease.allocated_calls, 10);
    assert!(!lease.settled);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
    assert_eq!(ctx.token.balance(&delegate), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);

    // `lease_created` is unchanged; `lease_delegated` records the courier.
    let created = LeaseCreated {
        lease_id,
        schema_version: EVENT_SCHEMA_VERSION,
        service_id,
        consumer: ctx.consumer.clone(),
        allocated_calls: 10,
        expires_at: 4_600,
        locked_deposit: RATE * 10,
        rate_per_call: RATE,
        reference_hash: BytesN::from_array(&env, &[0u8; 32]),
    };
    let delegated = LeaseDelegated {
        lease_id,
        schema_version: EVENT_SCHEMA_VERSION,
        delegate: delegate.clone(),
        consumer: ctx.consumer.clone(),
    };
    let expected = Vec::from_array(
        &env,
        [
            (ctx.registry_id(), created.topics(&env), created.data(&env)),
            (
                ctx.registry_id(),
                delegated.topics(&env),
                delegated.data(&env),
            ),
        ],
    );
    assert_eq!(events, expected);
}

#[test]
fn test_delegate_cannot_create_lease_without_consumer_authorization() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let delegate = Address::generate(&env);
    let registry_id = ctx.registry_id();

    // `setup` mocked every auth; this hands the host exactly one signature —
    // the delegate's — so anything requiring the consumer must now fail.
    env.mock_auths(&[MockAuth {
        address: &delegate,
        invoke: &MockAuthInvoke {
            contract: &registry_id,
            fn_name: "create_lease_for",
            args: (&delegate, &ctx.consumer, &service_id, &10u32, &3_600u64).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    let result =
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &10, &3_600);

    assert!(
        result.is_err(),
        "a delegate must not lock a consumer's deposit without the consumer's signature"
    );
    assert_eq!(ctx.registry.lease_count(), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_consumer_alone_cannot_create_a_delegated_lease() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let delegate = Address::generate(&env);
    let registry_id = ctx.registry_id();

    // The mirror case: the consumer signed, but the named delegate never did,
    // so the transaction that pays the fee cannot be attributed to it.
    env.mock_auths(&[MockAuth {
        address: &ctx.consumer,
        invoke: &MockAuthInvoke {
            contract: &registry_id,
            fn_name: "create_lease_for",
            args: (&delegate, &ctx.consumer, &service_id, &10u32, &3_600u64).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    let result =
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &10, &3_600);

    assert!(
        result.is_err(),
        "create_lease_for must authenticate the delegate too"
    );
    assert_eq!(ctx.registry.lease_count(), 0);
}

#[test]
fn test_delegated_lease_refund_belongs_to_the_consumer() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let delegate = Address::generate(&env);

    let lease_id = ctx
        .registry
        .create_lease_for(&delegate, &ctx.consumer, &service_id, &10, &100);

    // The delegate is not on the lease and cannot reclaim it.
    env.ledger().set_timestamp(1_100 + GRACE);
    assert_eq!(
        ctx.registry.try_revoke_expired_lease(&delegate, &lease_id),
        Err(Ok(Error::Unauthorized))
    );

    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&delegate), 0);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
}

#[test]
fn test_delegated_creation_enforces_the_same_preconditions() {
    let env = Env::default();
    let ctx = setup(&env);
    let delegate = Address::generate(&env);

    // The delegate path shares the creation checks, it does not bypass them.
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &999, &10, &3_600),
        Err(Ok(Error::ServiceNotFound))
    );
    let service_id = register_default_service(&env, &ctx);
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &0, &3_600),
        Err(Ok(Error::InvalidCalls))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &10, &0),
        Err(Ok(Error::InvalidDuration))
    );
    assert_eq!(ctx.registry.lease_count(), 0);
}

#[test]
fn test_delegated_creation_is_rejected_for_an_inactive_service() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let delegate = Address::generate(&env);
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);

    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &10, &3_600),
        Err(Ok(Error::ServiceInactive))
    );
    assert_eq!(ctx.registry.lease_count(), 0);
}

// ---------------------------------------------------------------------------
// Rate bound and deposit arithmetic
// ---------------------------------------------------------------------------

#[test]
fn test_rate_above_max_is_rejected_at_registration() {
    let env = Env::default();
    let ctx = setup(&env);

    // One over the bound, and the old unbounded extreme, both fail here.
    assert_eq!(
        ctx.registry.try_register_service(
            &ctx.provider,
            &(MAX_RATE_PER_CALL + 1),
            &endpoint_hash(&env)
        ),
        Err(Ok(Error::RateTooHigh))
    );
    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &i128::MAX, &endpoint_hash(&env)),
        Err(Ok(Error::RateTooHigh))
    );
    assert_eq!(ctx.registry.service_count(), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

#[test]
fn test_max_rate_is_accepted_and_leasable() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);

    let service_id =
        ctx.registry
            .register_service(&ctx.provider, &MAX_RATE_PER_CALL, &endpoint_hash(&env));
    assert_eq!(
        ctx.registry.get_service(&service_id).rate_per_call,
        MAX_RATE_PER_CALL
    );

    // The largest rate is still a service somebody can actually buy, which is
    // the property `MAX_RATE_PER_CALL = MAX_LEASE_DEPOSIT` exists to guarantee:
    // one call at the ceiling is exactly the largest fundable deposit.
    ctx.token.mint(&ctx.consumer, &MAX_RATE_PER_CALL);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);

    assert_eq!(
        ctx.registry.get_lease(&lease_id).locked_deposit,
        MAX_RATE_PER_CALL
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), MAX_RATE_PER_CALL);

    // Settling the whole allotment pays the same figure back out.
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &1);
    finalize_after_challenge_window(&env, &ctx, &lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), MAX_RATE_PER_CALL);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_rate_bound_keeps_deposit_math_inside_i128() {
    // The bound is defined as the deposit cap, so the worst product is the cap
    // times the largest `u32`: 10^12 * 4.3 x 10^9 < 2^72, against an `i128`
    // ceiling of 2^127. The lease-time multiplication cannot overflow.
    let worst_deposit = MAX_RATE_PER_CALL.checked_mul(u32::MAX as i128);
    assert!(
        worst_deposit.is_some(),
        "MAX_RATE_PER_CALL must keep every allowed deposit inside i128"
    );
    assert!(worst_deposit.unwrap() < i128::MAX);
}

#[test]
fn test_smallest_lease_round_trip() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_service_at(&env, &ctx, 1);

    // One call for one second at a rate of one: the smallest legal lease.
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &1);
    assert_eq!(ctx.registry.get_lease(&lease_id).locked_deposit, 1);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 1);

    env.ledger().set_timestamp(1_001);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &1);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    // The single unit of deposit pays out in full; nothing is refunded.
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 1,
            payout: 1,
            protocol_fee: 0,
            refund: 0,
        },
    );
    assert_eq!(ctx.token.balance(&ctx.provider), 1);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - 1);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_large_but_valid_deposit_is_accepted() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);

    // This test used `(1i128 << 62) * 2`, which fits `i128` with room to spare.
    // `MAX_LEASE_DEPOSIT` now sits far below that, so "large but valid" means
    // "large and still inside the bound": one unit under the cap, which is the
    // last amount the protocol accepts. The cap itself and `cap + 1` are covered
    // by the `MAX_LEASE_DEPOSIT` tests below.
    let rate: i128 = MAX_LEASE_DEPOSIT - 1;
    let service_id = ctx
        .registry
        .register_service(&ctx.provider, &rate, &endpoint_hash(&env));

    // Fund the consumer for the full deposit (rate * 1).
    ctx.token.mint(&ctx.consumer, &rate);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);

    assert_eq!(ctx.registry.get_lease(&lease_id).locked_deposit, rate);
}

#[test]
fn test_expiry_timestamp_overflow_reverts() {
    let env = Env::default();
    env.ledger().set_timestamp(u64::MAX);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &10, &1),
        Err(Ok(Error::Overflow))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

#[test]
fn test_error_codes_are_appended_not_renumbered() {
    // The `#[contracterror]` numbers are what clients switch on, so the
    // append-only rule needs a test rather than a comment: everything that
    // predates each PR keeps its number and `RateTooHigh` is the new tail.
    assert_eq!(Error::InvalidCalls as u32, 11);
    assert_eq!(Error::TokenNotSet as u32, 14);
    assert_eq!(Error::Overflow as u32, 15);
    assert_eq!(Error::DurationTooLong as u32, 16);
    assert_eq!(Error::DepositTooLarge as u32, 17);
    assert_eq!(Error::SettlementNotFound as u32, 28);
    assert_eq!(Error::InvalidEvidence as u32, 34);
    assert_eq!(Error::LeaseNotTransferable as u32, 35);
    assert_eq!(Error::InvalidConsumer as u32, 36);
    assert_eq!(Error::RateTooHigh as u32, 37);
}

// ---------------------------------------------------------------------------
// Status transitions
// ---------------------------------------------------------------------------

#[test]
fn test_lease_status_transitions() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Active);

    env.ledger().set_timestamp(4_600);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Expired);

    ctx.registry.settle_lease(&ctx.provider, &lease_id, &0);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
}

#[test]
fn test_is_lease_settleable_covers_expiry_boundary_consumption_and_final_states() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    assert!(!ctx.registry.is_lease_settleable(&lease_id));
    env.ledger().set_timestamp(1_099);
    assert!(!ctx.registry.is_lease_settleable(&lease_id));
    env.ledger().set_timestamp(1_100);
    assert!(ctx.registry.is_lease_settleable(&lease_id));

    let consumed_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let mut consumed = ctx.registry.get_lease(&consumed_id);
    consumed.used_calls = consumed.allocated_calls;
    env.as_contract(&ctx.registry_id(), || storage::save_lease(&env, &consumed));
    assert!(ctx.registry.is_lease_settleable(&consumed_id));

    ctx.registry.settle_lease(&ctx.provider, &lease_id, &0);
    assert!(!ctx.registry.is_lease_settleable(&lease_id));

    let revoked_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    env.ledger().set_timestamp(1_200 + GRACE);
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &revoked_id);
    assert!(!ctx.registry.is_lease_settleable(&revoked_id));
    assert_eq!(
        ctx.registry.try_is_lease_settleable(&999),
        Err(Ok(Error::LeaseNotFound))
    );
}

#[test]
fn test_lease_status_discriminants_are_stable() {
    let env = Env::default();
    use soroban_sdk::{IntoVal, TryFromVal, Val};

    // The ABI promises Active = 0, Expired = 1, Settled = 2, and `Revoked` is
    // appended as 3 — nothing renumbered, so old clients still decode history.
    let active: Val = LeaseStatus::Active.into_val(&env);
    let expired: Val = LeaseStatus::Expired.into_val(&env);
    let settled: Val = LeaseStatus::Settled.into_val(&env);
    let revoked: Val = LeaseStatus::Revoked.into_val(&env);

    assert_eq!(u32::try_from_val(&env, &active).unwrap(), 0u32);
    assert_eq!(u32::try_from_val(&env, &expired).unwrap(), 1u32);
    assert_eq!(u32::try_from_val(&env, &settled).unwrap(), 2u32);
    assert_eq!(u32::try_from_val(&env, &revoked).unwrap(), 3u32);
}

#[test]
fn test_lease_status_of_separates_revocation_from_settlement() {
    let env = Env::default();
    let consumer = Address::generate(&env);

    // Pure view over the stored lease plus the registry's revocation marker.
    let lease = |settled: bool| Lease {
        lease_id: 1,
        service_id: 1,
        consumer: consumer.clone(),
        allocated_calls: 10,
        used_calls: 0,
        created_at: 0,
        expires_at: 4_600,
        locked_deposit: RATE * 10,
        settled,
        reference_hash: BytesN::from_array(&env, &[0u8; 32]),
    };

    assert_eq!(
        LeaseStatus::of(&lease(false), 1_000, false),
        LeaseStatus::Active
    );
    assert_eq!(
        LeaseStatus::of(&lease(false), 4_600, false),
        LeaseStatus::Expired
    );
    assert_eq!(
        LeaseStatus::of(&lease(true), 1_000, false),
        LeaseStatus::Settled
    );
    assert_eq!(
        LeaseStatus::of(&lease(true), 4_600, false),
        LeaseStatus::Settled
    );
    // A reclaimed lease is `Revoked` regardless of the timestamp it is read at:
    // the funding path, not the clock, decides the terminal status.
    assert_eq!(
        LeaseStatus::of(&lease(true), 1_000, true),
        LeaseStatus::Revoked
    );
    assert_eq!(
        LeaseStatus::of(&lease(true), 9_999, true),
        LeaseStatus::Revoked
    );
}

#[test]
fn test_revoked_lease_is_not_reported_as_settled() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // Same service, same terms; only who closes the lease differs.
    let settled_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let revoked_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.registry
        .settle_lease(&ctx.provider, &settled_lease, &10);

    env.ledger().set_timestamp(4_600 + GRACE);
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &revoked_lease);

    assert_eq!(
        ctx.registry.lease_status(&settled_lease),
        LeaseStatus::Settled
    );
    assert_eq!(
        ctx.registry.lease_status(&revoked_lease),
        LeaseStatus::Revoked
    );
    assert_ne!(
        ctx.registry.lease_status(&settled_lease),
        ctx.registry.lease_status(&revoked_lease),
        "a reclaimed deposit must not read as provider revenue"
    );

    // The stored `settled` flag stays true for both: the lease struct layout is
    // frozen, so `Revoked` is carried by the marker, not by a new field.
    assert!(ctx.registry.get_lease(&settled_lease).settled);
    assert!(ctx.registry.get_lease(&revoked_lease).settled);
}

#[test]
fn test_settle_after_revoke_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    // A provider that arrives after the consumer reclaimed the escrow gets
    // nothing, and the lease stays `Revoked`.
    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &10),
        Err(Ok(Error::LeaseAlreadySettled))
    );
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats::zero()
    );
}

#[test]
fn test_revoked_lease_rejects_every_later_state_change() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);

    let attestation = UsageAttestation {
        lease_id,
        service_id,
        verified_calls: 10,
        valid_until: env.ledger().timestamp(),
        signature: BytesN::from_array(&env, &[0; 64]),
    };
    macro_rules! assert_rejected_without_event {
        ($attempt:expr, $error:expr, $name:literal) => {{
            assert_eq!($attempt, Err(Ok($error)), $name);
            assert!(
                env.events()
                    .all()
                    .filter_by_contract(&ctx.registry_id())
                    .events()
                    .is_empty(),
                "{} emitted an event for a rejected revoked-lease operation",
                $name
            );
        }};
    }

    assert_rejected_without_event!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &10),
        Error::LeaseAlreadySettled,
        "settle_lease"
    );
    assert_rejected_without_event!(
        ctx.registry
            .try_settle_lease_attested(&ctx.provider, &lease_id, &10, &attestation,),
        Error::AttestorNotConfigured,
        "settle_lease_attested"
    );
    assert_rejected_without_event!(
        ctx.registry
            .try_transfer_lease(&ctx.consumer, &lease_id, &Address::generate(&env),),
        Error::LeaseNotTransferable,
        "transfer_lease"
    );
    assert_rejected_without_event!(
        ctx.registry
            .try_request_early_cancel(&ctx.consumer, &lease_id),
        Error::LeaseAlreadySettled,
        "request_early_cancel"
    );
    assert_rejected_without_event!(
        ctx.registry
            .try_challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env)),
        Error::SettlementNotFound,
        "challenge_settlement"
    );

    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
}

#[test]
fn test_revoke_after_settle_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // Provider settles the full usage before expiry, then the grace window
    // opens: the consumer must not be able to convert a paid lease into a
    // refund, and the status must remain `Settled`.
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    finalize_after_challenge_window(&env, &ctx, &lease_id);
    env.ledger().set_timestamp(1_100 + GRACE);

    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::LeaseAlreadySettled))
    );
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 10);
}

#[test]
fn test_lease_status_unknown_lease() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry.try_lease_status(&42),
        Err(Ok(Error::LeaseNotFound))
    );
}

// ---------------------------------------------------------------------------
// Derived views across every lease state
//
// `remaining_calls` and `locked_balance` encode protocol semantics (what a
// consumer may still use, what is still owed), so they are pinned here for each
// state instead of only being read incidentally by the lifecycle tests.
// ---------------------------------------------------------------------------

#[test]
fn test_remaining_calls_equals_allocated_calls_immediately_after_create_lease() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // Two leases on the same service: the view is per lease, not per service.
    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &7, &3_600);
    let second = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &25, &3_600);

    assert_eq!(ctx.registry.remaining_calls(&first), 7);
    assert_eq!(ctx.registry.remaining_calls(&second), 25);
    assert_eq!(ctx.registry.lease_status(&first), LeaseStatus::Active);
    assert_eq!(ctx.registry.lease_status(&second), LeaseStatus::Active);

    // Nothing has been consumed or settled, so the full deposit is still locked.
    let lease = ctx.registry.get_lease(&first);
    assert_eq!(lease.used_calls, 0);
    assert_eq!(ctx.registry.locked_balance(&first), lease.locked_deposit);
}

#[test]
fn test_remaining_calls_is_zero_at_and_after_expiry() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // One second before expiry the full allotment is still usable.
    env.ledger().set_timestamp(1_099);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 10);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Active);

    // Expiry is inclusive: at `expires_at` nothing remains.
    env.ledger().set_timestamp(1_100);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Expired);

    // And it stays zero afterwards.
    env.ledger().set_timestamp(1_100 + GRACE);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);

    // Expiry does not release escrow: an unsettled lease still owes its deposit
    // until the provider settles or the consumer revokes.
    assert_eq!(
        ctx.registry.locked_balance(&lease_id),
        RATE * 10,
        "expired but unsettled leases still hold the deposit"
    );
}

#[test]
fn test_remaining_calls_and_locked_balance_are_zero_after_settle_lease() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // Expired, partially consumed settlement: 6 paid, 4 refunded.
    env.ledger().set_timestamp(1_100);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);

    // The lease is settled from the consumer's point of view, but its escrow
    // stays locked until the proposal is finalized.
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), RATE * 10);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);

    env.ledger().set_timestamp(1_100 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_remaining_calls_and_locked_balance_are_zero_after_revoke_expired_lease() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
}

/// Issue #37: a consumer revocation closes the lease without crediting the
/// provider. The legacy settled flag remains true, but the distinct Revoked
/// status must be preserved so clients do not mistake a refund for revenue.
#[test]
fn test_revoked_expired_lease_exposes_finalized_zero_balance_views() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let deposit = RATE * 10;

    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Active);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 10);
    assert_eq!(ctx.registry.locked_balance(&lease_id), deposit);

    env.ledger().set_timestamp(1_100 + GRACE);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Expired);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), deposit);

    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    assert!(ctx.registry.get_lease(&lease_id).settled);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
}

#[test]
fn test_derived_lease_views_report_unknown_lease() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry.try_remaining_calls(&42),
        Err(Ok(Error::LeaseNotFound))
    );
    assert_eq!(
        ctx.registry.try_locked_balance(&42),
        Err(Ok(Error::LeaseNotFound))
    );
}

#[test]
fn test_service_count_after_each_kind_of_mutation() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(ctx.registry.service_count(), 0);

    let first = register_default_service(&env, &ctx);
    assert_eq!(ctx.registry.service_count(), 1);

    let second = register_default_service(&env, &ctx);
    assert_eq!(ctx.registry.service_count(), 2);

    // Mutating an existing service is not a registration.
    ctx.registry
        .set_service_active(&ctx.provider, &first, &false);
    assert_eq!(ctx.registry.service_count(), 2);

    ctx.registry
        .update_service(&ctx.provider, &first, &150, &endpoint_hash(&env));
    assert_eq!(ctx.registry.service_count(), 2);

    ctx.registry
        .set_service_active(&ctx.provider, &first, &true);
    assert_eq!(ctx.registry.service_count(), 2);

    // A rejected registration allocates no id.
    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &0, &endpoint_hash(&env)),
        Err(Ok(Error::InvalidRate))
    );
    assert_eq!(ctx.registry.service_count(), 2);
    assert_eq!(ctx.registry.get_service(&second).service_id, second);
}

#[test]
fn test_lease_count_after_each_kind_of_mutation() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(ctx.registry.lease_count(), 0);

    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    assert_eq!(ctx.registry.lease_count(), 1);

    let second = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &5, &100);
    assert_eq!(ctx.registry.lease_count(), 2);

    // Settlement is a lease mutation, not a creation.
    ctx.registry.settle_lease(&ctx.provider, &first, &10);
    assert_eq!(ctx.registry.lease_count(), 2);

    // Neither is a revoke.
    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &second);
    assert_eq!(ctx.registry.lease_count(), 2);

    // A rejected create allocates no id either.
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &0, &3_600),
        Err(Ok(Error::InvalidCalls))
    );
    assert_eq!(ctx.registry.lease_count(), 2);
}

// ---------------------------------------------------------------------------
// Soroban contract events
// ---------------------------------------------------------------------------

#[test]
fn test_init_emits_event() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);

    registry.init(&admin);

    assert_single_event(
        &env,
        &registry_id,
        &RegistryInitialized {
            schema_version: EVENT_SCHEMA_VERSION,
            admin,
        },
    );
}

#[test]
fn test_registry_initialized_event_reports_the_stored_admin() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);

    registry.init(&admin);

    // Read the event before any further invocation: the host resets events
    // per call.
    assert_single_event(
        &env,
        &registry_id,
        &RegistryInitialized {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: admin.clone(),
        },
    );
    assert_eq!(registry.get_admin(), admin);
}

#[test]
fn test_rejected_second_init_emits_no_event() {
    let env = Env::default();
    let ctx = setup(&env);
    let usurper = Address::generate(&env);

    assert_eq!(
        ctx.registry.try_init(&usurper),
        Err(Ok(Error::AlreadyInitialized))
    );

    // A rejected init must not publish an event nor replace the admin.
    assert!(
        env.events().all().events().is_empty(),
        "rejected init must not emit an event"
    );
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
}

#[test]
fn test_set_token_emits_event() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &EscrowTokenSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            token: ctx.token.address.clone(),
        },
    );
}

#[test]
fn test_service_registration_emits_event() {
    let env = Env::default();
    let ctx = setup(&env);

    let service_id = register_default_service(&env, &ctx);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceRegistered {
            schema_version: EVENT_SCHEMA_VERSION,
            service_id,
            provider: ctx.provider.clone(),
            rate_per_call: RATE,
            endpoint_hash: endpoint_hash(&env),
        },
    );
}

#[test]
fn test_service_status_change_emits_event() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceStatusChanged {
            schema_version: EVENT_SCHEMA_VERSION,
            service_id,
            provider: ctx.provider.clone(),
            is_active: false,
        },
    );
}

#[test]
fn test_lease_lifecycle_emits_events() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCreated {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            service_id,
            consumer: ctx.consumer.clone(),
            allocated_calls: 10,
            expires_at: 4_600,
            locked_deposit: RATE * 10,
            rate_per_call: RATE,
            reference_hash: BytesN::from_array(&env, &[0u8; 32]),
        },
    );

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettlementProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 6,
            payout: RATE * 6,
            refund: RATE * 4,
            challengeable_until: 4_601 + WINDOW,
        },
    );

    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 6,
            payout: RATE * 6,
            protocol_fee: 0,
            refund: RATE * 4,
        },
    );
}

#[test]
fn test_revoke_emits_event() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseRevoked {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
            refund: RATE * 10,
        },
    );
}

// ---------------------------------------------------------------------------
// Event ordering across a lease lifecycle
// ---------------------------------------------------------------------------

/// Test-only driver that runs two registry entry points inside one invocation.
///
/// `env.events().all()` only reports the events of the last contract
/// invocation, so `create_lease` then `settle_lease` cannot be observed as one
/// ordered stream from the test client alone. The driver makes both calls in a
/// single top-level invocation, which is the same event stream an indexer sees
/// for a transaction that does both.
#[contract]
pub struct LifecycleDriver;

#[contractimpl]
impl LifecycleDriver {
    pub fn create_then_settle(
        env: Env,
        registry: Address,
        consumer: Address,
        service_id: u64,
        calls: u32,
        duration_secs: u64,
    ) -> u64 {
        let client = KeyLeaseRegistryClient::new(&env, &registry);
        // The driver is the root invocation, so it has to carry the auth the
        // registry requires from the consumer and the provider.
        consumer.require_auth();
        let lease_id = client.create_lease(&consumer, &service_id, &calls, &duration_secs);
        let provider = client.get_service(&service_id).provider;
        provider.require_auth();
        // Paying for every allocated call lets the provider settle before
        // expiry, so the whole lifecycle fits in one invocation.
        client.settle_lease(&provider, &lease_id, &calls);
        lease_id
    }
}

/// Assert the registry published exactly `first` then `second`, in that order,
/// during the last invocation.
fn assert_two_events<A: Event, B: Event>(env: &Env, contract: &Address, first: &A, second: &B) {
    let expected = Vec::from_array(
        env,
        [
            (contract.clone(), first.topics(env), first.data(env)),
            (contract.clone(), second.topics(env), second.data(env)),
        ],
    );
    assert_eq!(env.events().all().filter_by_contract(contract), expected);
}

#[test]
fn test_create_then_settle_events_are_ordered() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let driver_id = env.register(LifecycleDriver, ());
    let driver = LifecycleDriverClient::new(&env, &driver_id);

    let lease_id =
        driver.create_then_settle(&ctx.registry_id(), &ctx.consumer, &service_id, &10, &3_600);

    // Exactly two registry events, in lifecycle order: creation then the
    // settlement proposal. Funds do not leave escrow until the challenge
    // window closes, which is a separate invocation.
    assert_two_events(
        &env,
        &ctx.registry_id(),
        &LeaseCreated {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            service_id,
            consumer: ctx.consumer.clone(),
            allocated_calls: 10,
            expires_at: 4_600,
            locked_deposit: RATE * 10,
            rate_per_call: RATE,
            reference_hash: BytesN::from_array(&env, &[0u8; 32]),
        },
        &LeaseSettlementProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 10,
            payout: RATE * 10,
            refund: 0,
            challengeable_until: 1_000 + CHALLENGE_WINDOW_SECS,
        },
    );
}

#[test]
fn test_create_then_revoke_events_are_ordered() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCreated {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            service_id,
            consumer: ctx.consumer.clone(),
            allocated_calls: 10,
            expires_at: 1_100,
            locked_deposit: RATE * 10,
            rate_per_call: RATE,
            reference_hash: BytesN::from_array(&env, &[0u8; 32]),
        },
    );

    // The revoke only becomes legal once expiry plus grace has elapsed, which
    // is a later invocation, so it is asserted as exactly one event too.
    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseRevoked {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
            refund: RATE * 10,
        },
    );
}

// ---------------------------------------------------------------------------
// Soroban lifecycle: metadata, upgrades, storage bounds
// ---------------------------------------------------------------------------

#[test]
fn test_version_matches_contract_metadata() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry.version(),
        soroban_sdk::String::from_str(&env, "0.4.0")
    );
}

#[test]
fn test_propose_upgrade_records_hash_and_execution_ledger() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let new_wasm_hash = BytesN::from_array(&env, &[9u8; 32]);

    ctx.registry.propose_upgrade(&ctx.admin, &new_wasm_hash);

    // Read events before any further invocation: the host resets them per call.
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &UpgradeProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            new_wasm_hash: new_wasm_hash.clone(),
            execute_after: 1_000 + UPGRADE_DELAY_SECS,
        },
    );
    let pending = ctx.registry.get_pending_upgrade().expect("pending upgrade");
    assert_eq!(pending.new_wasm_hash, new_wasm_hash);
    assert_eq!(pending.execute_after, 1_000 + UPGRADE_DELAY_SECS);
}

#[test]
fn test_propose_upgrade_rejects_all_zero_hash() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let zero_hash = BytesN::from_array(&env, &[0u8; 32]);

    assert_eq!(
        ctx.registry.try_propose_upgrade(&ctx.admin, &zero_hash),
        Err(Ok(Error::InvalidWasmHash))
    );
    assert!(
        env.events().all().events().is_empty(),
        "rejected zero hash must not emit an event"
    );
    assert!(ctx.registry.get_pending_upgrade().is_none());

    // A real hash still occupies the pending slot after the rejection.
    let nonzero_hash = BytesN::from_array(&env, &[1u8; 32]);
    ctx.registry.propose_upgrade(&ctx.admin, &nonzero_hash);
    let pending = ctx.registry.get_pending_upgrade().expect("pending upgrade");
    assert_eq!(pending.new_wasm_hash, nonzero_hash);
}

#[test]
fn test_execute_upgrade_before_delay_fails() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let new_wasm_hash = BytesN::from_array(&env, &[9u8; 32]);
    ctx.registry.propose_upgrade(&ctx.admin, &new_wasm_hash);

    // One second short of the recorded execution ledger.
    env.ledger().set_timestamp(1_000 + UPGRADE_DELAY_SECS - 1);
    assert_eq!(
        ctx.registry.try_execute_upgrade(&ctx.admin),
        Err(Ok(Error::UpgradeDelayNotElapsed))
    );
    // A failed execution must not consume the proposal.
    let pending = ctx.registry.get_pending_upgrade().expect("pending upgrade");
    assert_eq!(pending.new_wasm_hash, new_wasm_hash);
    assert_eq!(pending.execute_after, 1_000 + UPGRADE_DELAY_SECS);
}

#[test]
fn test_execute_upgrade_after_delay_reports_hash_and_ledger() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let wasm_hash = env.deployer().upload_contract_wasm(UPGRADE_TEST_WASM);
    ctx.registry.propose_upgrade(&ctx.admin, &wasm_hash);

    // At the recorded ledger, execution becomes legal.
    env.ledger().set_timestamp(1_000 + UPGRADE_DELAY_SECS);
    ctx.registry.execute_upgrade(&ctx.admin);

    // The install swaps the contract code, so all registry reads happen before
    // execution. Host-level events remain readable afterwards.
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ContractUpgraded {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            new_wasm_hash: wasm_hash,
            execute_after: 1_000 + UPGRADE_DELAY_SECS,
        },
    );
}

#[test]
fn test_contract_upgraded_event_reports_admin_and_hash() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    // The test Wasm is fixed, so its 32-byte hash is fixed too.
    let fixed_wasm_hash = env.deployer().upload_contract_wasm(UPGRADE_TEST_WASM);
    ctx.registry.propose_upgrade(&ctx.admin, &fixed_wasm_hash);

    env.ledger().set_timestamp(1_000 + UPGRADE_DELAY_SECS);
    ctx.registry.execute_upgrade(&ctx.admin);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ContractUpgraded {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            new_wasm_hash: fixed_wasm_hash,
            execute_after: 1_000 + UPGRADE_DELAY_SECS,
        },
    );
}

#[test]
fn test_non_admin_upgrade_emits_no_event() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let impostor = Address::generate(&env);
    let fixed_wasm_hash = env.deployer().upload_contract_wasm(UPGRADE_TEST_WASM);
    ctx.registry.propose_upgrade(&ctx.admin, &fixed_wasm_hash);

    env.ledger().set_timestamp(1_000 + UPGRADE_DELAY_SECS);
    assert_eq!(
        ctx.registry.try_execute_upgrade(&impostor),
        Err(Ok(Error::Unauthorized))
    );

    // A rejected upgrade publishes nothing and leaves the proposal pending.
    assert!(
        env.events().all().events().is_empty(),
        "rejected upgrade must not emit an event"
    );
    assert!(ctx.registry.get_pending_upgrade().is_some());
}

#[test]
fn test_cancel_upgrade_prevents_execution() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let new_wasm_hash = BytesN::from_array(&env, &[9u8; 32]);
    ctx.registry.propose_upgrade(&ctx.admin, &new_wasm_hash);

    ctx.registry.cancel_upgrade(&ctx.admin);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &UpgradeCancelled {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            new_wasm_hash: new_wasm_hash.clone(),
        },
    );
    assert!(ctx.registry.get_pending_upgrade().is_none());
    env.ledger().set_timestamp(1_000 + UPGRADE_DELAY_SECS);
    assert_eq!(
        ctx.registry.try_execute_upgrade(&ctx.admin),
        Err(Ok(Error::NoPendingUpgrade))
    );
}

#[test]
fn test_upgrade_entry_points_are_admin_only() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let impostor = Address::generate(&env);
    let new_wasm_hash = BytesN::from_array(&env, &[9u8; 32]);

    assert_eq!(
        ctx.registry.try_propose_upgrade(&impostor, &new_wasm_hash),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_cancel_upgrade(&impostor),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_execute_upgrade(&impostor),
        Err(Ok(Error::Unauthorized))
    );
    assert!(ctx.registry.get_pending_upgrade().is_none());
}

#[test]
fn test_reproposal_restarts_the_delay() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, _service_id) = setup_with_service(&env);
    let first_hash = BytesN::from_array(&env, &[1u8; 32]);
    let second_hash = BytesN::from_array(&env, &[2u8; 32]);
    ctx.registry.propose_upgrade(&ctx.admin, &first_hash);

    env.ledger().set_timestamp(1_000 + UPGRADE_DELAY_SECS - 1);
    ctx.registry.propose_upgrade(&ctx.admin, &second_hash);

    let pending = ctx.registry.get_pending_upgrade().expect("pending upgrade");
    assert_eq!(pending.new_wasm_hash, second_hash);
    assert_eq!(
        pending.execute_after,
        1_000 + UPGRADE_DELAY_SECS - 1 + UPGRADE_DELAY_SECS
    );
    assert_eq!(
        ctx.registry.try_execute_upgrade(&ctx.admin),
        Err(Ok(Error::UpgradeDelayNotElapsed))
    );
}

// A successful upgrade installs a real Wasm uploaded with
// `stellar contract upload`, which the unit-test host cannot fabricate (it
// requires a valid `contractspecv0` metadata section). The success path is
// exercised end to end by `scripts/upgrade.sh` against
// Testnet; here we pin the authorization guard.

#[test]
fn test_duration_above_max_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry.try_create_lease(
            &ctx.consumer,
            &service_id,
            &10,
            &(MAX_LEASE_DURATION_SECS + 1)
        ),
        Err(Ok(Error::DurationTooLong))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

#[test]
fn test_max_duration_is_accepted() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let lease_id =
        ctx.registry
            .create_lease(&ctx.consumer, &service_id, &10, &MAX_LEASE_DURATION_SECS);
    assert_eq!(
        ctx.registry.get_lease(&lease_id).expires_at,
        1_000 + MAX_LEASE_DURATION_SECS
    );
}

// ---------------------------------------------------------------------------
// Maximum deposit bound (MAX_LEASE_DEPOSIT)
// ---------------------------------------------------------------------------

/// Register a service at an explicit rate and return its id. The deposit bound
/// lives in the `rate × requested_calls` product, so these tests need rates far
/// outside the `RATE` the rest of the suite uses.
fn register_service_at(env: &Env, ctx: &Ctx, rate: i128) -> u64 {
    ctx.registry
        .register_service(&ctx.provider, &rate, &endpoint_hash(env))
}

#[test]
fn test_deposit_exactly_at_max_is_accepted() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_service_at(&env, &ctx, MAX_LEASE_DEPOSIT);
    ctx.token.mint(&ctx.consumer, &MAX_LEASE_DEPOSIT);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);

    assert_eq!(
        ctx.registry.get_lease(&lease_id).locked_deposit,
        MAX_LEASE_DEPOSIT
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

#[test]
fn test_deposit_one_above_max_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    // A rate of `MAX_LEASE_DEPOSIT + 1` can no longer be listed at all —
    // `MAX_RATE_PER_CALL` equals the deposit cap — so the product is composed
    // instead: 1_000_000_000_001 = 10_001 x 99_990_001, one unit over the cap
    // from two prices the protocol both accepts.
    let service_id = register_service_at(&env, &ctx, 10_001);
    let calls: u32 = 99_990_001;
    // Fund the lease the bound is meant to stop: the consumer could otherwise
    // afford it, and a passing assertion would only be proving poverty.
    ctx.token.mint(&ctx.consumer, &(MAX_LEASE_DEPOSIT + 1));
    let funded = ctx.token.balance(&ctx.consumer);
    let leases_before = ctx.registry.lease_count();

    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &calls, &3_600),
        Err(Ok(Error::DepositTooLarge))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), funded);
    assert_eq!(
        ctx.registry.lease_count(),
        leases_before,
        "the bound must reject before the lease id is allocated"
    );
}

#[test]
fn test_deposit_bound_applies_to_the_product_not_the_rate() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    // Every input is well under the bound; only their product crosses it, which
    // is the case a rate-only check would let through.
    let service_id = register_service_at(&env, &ctx, 1_000_000);
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &1_000_001, &3_600),
        Err(Ok(Error::DepositTooLarge))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

#[test]
fn test_the_two_bounds_fire_at_different_entry_points() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    // `MAX_RATE_PER_CALL` guards the listing and `MAX_LEASE_DEPOSIT` guards the
    // lease, so the extreme rate this test used to reach through
    // `create_lease` is now stopped one call earlier and for a different
    // reason. The two errors stay distinguishable for clients, and the
    // multiplication itself can no longer overflow: the worst legal product is
    // `MAX_RATE_PER_CALL * u32::MAX < 2^72`, inside `i128` by ~10^17.
    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &(i128::MAX / 2), &endpoint_hash(&env)),
        Err(Ok(Error::RateTooHigh))
    );
    assert_eq!(ctx.registry.service_count(), 0);

    // A product that crosses the deposit cap while both inputs stay legal is
    // still `DepositTooLarge`, not an arithmetic failure.
    let service_id = register_service_at(&env, &ctx, MAX_RATE_PER_CALL);
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &2, &3_600),
        Err(Ok(Error::DepositTooLarge))
    );
    // Neither rejection moved escrow: this is the claim `#160`'s
    // `test_rate_math_overflow_reverts_deposit` made through `Error::Overflow`,
    // which the price bound now makes unreachable.
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.registry.lease_count(), 0);
}

// ---------------------------------------------------------------------------
// Stellar Asset Contract (SAC) integration
// ---------------------------------------------------------------------------

#[test]
fn test_escrow_runs_on_the_stellar_asset_contract() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_000);

    let admin = Address::generate(&env);
    let provider = Address::generate(&env);
    let consumer = Address::generate(&env);

    // The same contract Stellar deploys for a wrapped native asset (XLM).
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    let sac_id = sac.address();
    token::StellarAssetClient::new(&env, &sac_id).mint(&consumer, &FUNDING);

    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);
    registry.init(&admin);
    registry.set_token(&admin, &sac_id);

    let service_id = registry.register_service(&provider, &RATE, &endpoint_hash(&env));
    let lease_id = registry.create_lease(&consumer, &service_id, &10, &3_600);

    let sac_client = token::Client::new(&env, &sac_id);
    assert_eq!(sac_client.balance(&consumer), FUNDING - RATE * 10);
    assert_eq!(sac_client.balance(&registry_id), RATE * 10);

    env.ledger().set_timestamp(4_601);
    registry.settle_lease(&provider, &lease_id, &4);
    // The Stellar asset contract is only touched when the proposal finalizes.
    env.ledger().set_timestamp(4_601 + CHALLENGE_WINDOW_SECS);
    registry.finalize_settlement(&lease_id);

    assert_eq!(sac_client.balance(&provider), RATE * 4);
    assert_eq!(
        sac_client.balance(&consumer),
        FUNDING - RATE * 10 + RATE * 6
    );
    assert_eq!(sac_client.balance(&registry_id), 0);
}

// ---------------------------------------------------------------------------
// Re-entrancy hardening (checks-effects-interactions)
// ---------------------------------------------------------------------------

#[test]
fn test_reentrant_token_cannot_settle_a_lease_twice() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_hostile(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.token.arm_reentry(
        &ctx.registry_id(),
        &ReentryTarget::SettleLease(ctx.provider.clone(), lease_id),
    );
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);

    // Proposing moves no funds; the re-entrant token is exercised when the
    // settlement is finalized.
    env.ledger().set_timestamp(4_601 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&lease_id);

    assert!(
        ctx.token.blocked(),
        "re-entrant settle_lease should have been rejected"
    );
    assert!(ctx.registry.get_lease(&lease_id).settled);
}

/// Each distinct transfer leg attempts the callback. Soroban rejects live
/// re-entry at the host boundary; a subsequent direct call must also hit the
/// contract's explicit finalized-state guard.
#[test]
fn test_reentrant_token_cannot_finalize_settlement_twice() {
    for leg in 0..3 {
        let env = Env::default();
        env.ledger().set_timestamp(1_000);
        let (ctx, service_id) = setup_hostile(&env);
        let fee_recipient = Address::generate(&env);
        ctx.registry.set_protocol_fee(
            &ctx.admin,
            &MAX_PROTOCOL_FEE_BPS,
            &Some(fee_recipient.clone()),
        );
        let lease_id = ctx
            .registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);
        env.ledger().set_timestamp(4_601);
        ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
        let settlement = ctx.registry.get_settlement(&lease_id);
        let recipient = [&ctx.provider, &fee_recipient, &ctx.consumer][leg];
        ctx.token.arm_reentry_to(
            &ctx.registry_id(),
            &ReentryTarget::FinalizeSettlement(lease_id),
            recipient,
        );
        env.ledger().set_timestamp(settlement.challengeable_until);
        ctx.registry.finalize_settlement(&lease_id);
        assert!(
            ctx.token.blocked(),
            "callback on leg {leg} was not rejected"
        );
        assert_eq!(
            ctx.token.reentry_error(),
            None,
            "the host rejects live re-entry"
        );
        let fee = RATE * 6 / 10;
        let payout = RATE * 6 - fee;
        assert_eq!(ctx.token.balance(&ctx.provider), payout);
        assert_eq!(ctx.token.balance(&fee_recipient), fee);
        assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 6);
        assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
        assert_eq!(
            ctx.registry.get_settlement(&lease_id).state,
            SettlementState::Finalized
        );
        assert_eq!(
            ctx.registry.service_stats(&service_id),
            ServiceStats {
                settled_leases: 1,
                settled_calls: 6,
                total_payout: payout,
            }
        );
        assert_eq!(
            ctx.registry.try_finalize_settlement(&lease_id),
            Err(Ok(Error::SettlementFinalized))
        );
        assert_eq!(ctx.token.balance(&ctx.provider), payout);
        assert_eq!(ctx.token.balance(&fee_recipient), fee);
        assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 6);
        assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    }
}

#[test]
fn test_reentrant_token_cannot_revoke_expired_lease_twice() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_hostile(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.token.arm_reentry(
        &ctx.registry_id(),
        &ReentryTarget::RevokeExpiredLease(ctx.consumer.clone(), lease_id),
    );
    env.ledger().set_timestamp(4_600 + GRACE + 1);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    assert!(
        ctx.token.blocked(),
        "re-entrant revoke_expired_lease should have been rejected"
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

/// Independently attack the provider payout and consumer refund. The host
/// rejects the callback before executing registry code, while the direct
/// repeat verifies the contract-level LeaseAlreadySettled guard.
#[test]
fn test_reentrant_token_cannot_approve_early_cancel_twice() {
    for leg in 0..2 {
        let env = Env::default();
        env.ledger().set_timestamp(1_000);
        let (ctx, service_id) = setup_hostile(&env);
        let lease_id = ctx
            .registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);
        ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
        let recipient = [&ctx.provider, &ctx.consumer][leg];
        ctx.token.arm_reentry_to(
            &ctx.registry_id(),
            &ReentryTarget::ApproveEarlyCancellation(ctx.provider.clone(), lease_id, 4),
            recipient,
        );
        ctx.registry
            .approve_early_cancel(&ctx.provider, &lease_id, &4);
        assert!(
            ctx.token.blocked(),
            "callback on leg {leg} was not rejected"
        );
        assert_eq!(
            ctx.token.reentry_error(),
            None,
            "the host rejects live re-entry"
        );
        assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
        assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
        assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 4);
        assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
        let stats = ServiceStats {
            settled_leases: 1,
            settled_calls: 4,
            total_payout: RATE * 4,
        };
        assert_eq!(ctx.registry.service_stats(&service_id), stats);
        assert_eq!(
            ctx.registry
                .try_approve_early_cancel(&ctx.provider, &lease_id, &4),
            Err(Ok(Error::LeaseAlreadySettled))
        );
        assert_eq!(ctx.registry.service_stats(&service_id), stats);
        assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
        assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 4);
        assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    }
}

// ---------------------------------------------------------------------------
// Event schema versioning
// ---------------------------------------------------------------------------

/// The `schema_version` an indexer actually sees: decoded out of the event's
/// XDR payload map rather than from the Rust struct that produced it.
fn wire_schema_version(env: &Env, event: &xdr::ContractEvent) -> Option<u32> {
    let xdr::ContractEventBody::V0(body) = &event.body;
    let data = Val::try_from_val(env, &body.data).ok()?;
    let payload = Map::<Symbol, Val>::try_from_val(env, &data).ok()?;
    let raw = payload.get(Symbol::new(env, "schema_version"))?;
    u32::try_from_val(env, &raw).ok()
}

/// Assert every event the registry published in the last invocation carries the
/// current schema version in its payload. Panics when the registry published
/// nothing, so this can never pass by accident.
///
/// The expected value is a literal, not `EVENT_SCHEMA_VERSION`: a test that read
/// the constant back would pass even if the constant were raised on its own,
/// which is exactly the drift this has to catch. `contractmeta!` takes no path
/// expression, so the metadata literal in `lib.rs` is the third copy of this
/// number and has to move with it.
fn assert_events_are_versioned(env: &Env, registry: &Address) {
    let all = env.events().all();
    let mut published = 0u32;
    for event in all.filter_by_contract(registry).events() {
        assert_eq!(
            wire_schema_version(env, event),
            Some(2),
            "registry event without the published payload version: {:?}",
            event.body
        );
        published += 1;
    }
    assert!(published > 0, "expected the registry to publish an event");
}

#[test]
fn test_init_event_is_versioned_on_the_wire() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let registry_id = env.register(KeyLeaseRegistry, ());

    KeyLeaseRegistryClient::new(&env, &registry_id).init(&admin);

    assert_events_are_versioned(&env, &registry_id);
}

#[test]
fn test_service_and_lease_events_are_versioned() {
    let env = Env::default();
    let ctx = setup(&env);
    let registry_id = ctx.registry_id();

    // The configuration setters are repeatable, so EscrowTokenSet and
    // ProtocolFeeSet are reachable without a second registry deployment.
    let placeholder = env.register(MockToken, ());
    ctx.registry.set_token(&ctx.admin, &placeholder);
    assert_events_are_versioned(&env, &registry_id);
    ctx.registry.set_token(&ctx.admin, &ctx.token.address);

    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(Address::generate(&env)));
    assert_events_are_versioned(&env, &registry_id);
    ctx.registry.set_protocol_fee(&ctx.admin, &0, &None);

    let service_id = register_default_service(&env, &ctx);
    assert_events_are_versioned(&env, &registry_id);

    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);
    assert_events_are_versioned(&env, &registry_id);
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &true);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    assert_events_are_versioned(&env, &registry_id);

    env.ledger().set_timestamp(3_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &4);
    assert_events_are_versioned(&env, &registry_id);
}

#[test]
fn test_revoke_event_is_versioned() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    env.ledger().set_timestamp(3_601 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    assert_events_are_versioned(&env, &ctx.registry_id());
}

#[test]
fn test_schema_version_is_payload_only_topics_stay_put() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Topics are positional: an indexer reads `lease_created` at index 0 and the
    // `lease_id` at index 1. Versioning had to go in the payload map, where a
    // new key is additive, so pin the topic layout against a future "just add a
    // topic" change.
    let all = env.events().all();
    let events = all.filter_by_contract(&ctx.registry_id());
    let xdr::ContractEventBody::V0(body) = &events.events()[0].body;
    assert_eq!(body.topics.len(), 2);
    let name: Val = Symbol::new(&env, "lease_created").into_val(&env);
    let id: Val = lease_id.into_val(&env);
    assert_eq!(
        body.topics.first(),
        Some(&xdr::ScVal::try_from_val(&env, &name).unwrap())
    );
    assert_eq!(
        body.topics.get(1),
        Some(&xdr::ScVal::try_from_val(&env, &id).unwrap())
    );
}

/// Indexers filter by `lease_created` plus `lease_id`, so the topic order and
/// every payload key are part of the public interface. Pin both against the
/// wire XDR: exactly two topics, and exactly the seven lease fields plus
/// `schema_version` in the payload.
#[test]
fn test_lease_created_event_topics_and_payload_are_exact() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    let all = env.events().all();
    let events = all.filter_by_contract(&ctx.registry_id());
    assert_eq!(
        events.events().len(),
        1,
        "exactly one lease_created event per lease"
    );
    let xdr::ContractEventBody::V0(body) = &events.events()[0].body;

    // Topics are positional: index 0 is the event name, index 1 the lease id.
    assert_eq!(body.topics.len(), 2);
    let name: Val = Symbol::new(&env, "lease_created").into_val(&env);
    let id: Val = lease_id.into_val(&env);
    assert_eq!(
        body.topics.first(),
        Some(&xdr::ScVal::try_from_val(&env, &name).unwrap())
    );
    assert_eq!(
        body.topics.get(1),
        Some(&xdr::ScVal::try_from_val(&env, &id).unwrap())
    );

    let lease = ctx.registry.get_lease(&lease_id);
    let service_rate = ctx.registry.get_service(&service_id).rate_per_call;
    let data = Val::try_from_val(&env, &body.data).unwrap();
    let payload = Map::<Symbol, Val>::try_from_val(&env, &data).unwrap();

    // Seven lease fields plus the schema version, and nothing else: an indexer
    // decoding by key must see exactly this map. Reading all eight documented
    // keys out of an eight-key map also proves no extra field is present.
    assert_eq!(payload.len(), 8);
    let field = |name: &str| payload.get(Symbol::new(&env, name)).unwrap();
    assert_eq!(
        u32::try_from_val(&env, &field("schema_version")).unwrap(),
        EVENT_SCHEMA_VERSION
    );
    assert_eq!(
        u64::try_from_val(&env, &field("service_id")).unwrap(),
        lease.service_id
    );
    assert_eq!(
        Address::try_from_val(&env, &field("consumer")).unwrap(),
        lease.consumer
    );
    assert_eq!(
        u32::try_from_val(&env, &field("allocated_calls")).unwrap(),
        lease.allocated_calls
    );
    assert_eq!(
        u64::try_from_val(&env, &field("expires_at")).unwrap(),
        lease.expires_at
    );
    assert_eq!(
        i128::try_from_val(&env, &field("locked_deposit")).unwrap(),
        lease.locked_deposit
    );
    assert_eq!(
        i128::try_from_val(&env, &field("rate_per_call")).unwrap(),
        service_rate,
        "payload carries the service rate snapshot"
    );
    assert_eq!(
        BytesN::<32>::try_from_val(&env, &field("reference_hash")).unwrap(),
        BytesN::from_array(&env, &[0u8; 32]),
        "plain create_lease reports the absent reference"
    );

    // The values the map carries are the created lease's terms, not defaults.
    assert_eq!(lease.allocated_calls, 10);
    assert_eq!(lease.expires_at, 1_000 + 3_600);
    assert_eq!(lease.locked_deposit, RATE * 10);
}

// ---------------------------------------------------------------------------
// TTL maintenance: pure reads and explicit bumps
// ---------------------------------------------------------------------------

/// Advance the ledger to the first moment an entry created `horizon` ledgers ago
/// is due for an extension, i.e. one ledger inside the bump threshold.
///
/// Every "reads must not bump" assertion has to be taken here: at any earlier
/// point there is nothing to bump, and the assertion would hold vacuously.
fn advance_until_bump_is_due(env: &Env, horizon: u32) {
    let seq = env.ledger().sequence();
    env.ledger()
        .set_sequence_number(seq + horizon - LEDGER_BUMP_THRESHOLD + 1);
}

/// Ledger effects of the invocation that just ran, as
/// `(persistent rent bumps, ledger writes, rent fee in stroops)`.
fn last_invocation(env: &Env) -> (u32, u32, i64) {
    let resources = env.cost_estimate().resources();
    let fee = env.cost_estimate().fee();
    (
        resources.persistent_entry_rent_bumps,
        resources.write_entries,
        fee.persistent_entry_rent,
    )
}

/// Compare each bundled value with its established individual view and ensure
/// the bundle invocation itself writes nothing or charges any persistent rent.
fn assert_lease_bundle(
    env: &Env,
    ctx: &Ctx<'_>,
    lease_id: u64,
    status: LeaseStatus,
    remaining: u32,
    balance: i128,
    settlement_state: Option<SettlementState>,
) {
    let bundle = ctx.registry.get_lease_bundle(&lease_id);
    assert_eq!(last_invocation(env), (0, 0, 0));
    assert_eq!(bundle.lease, ctx.registry.get_lease(&lease_id));
    assert_eq!(bundle.status, status);
    assert_eq!(bundle.status, ctx.registry.lease_status(&lease_id));
    assert_eq!(bundle.remaining_calls, remaining);
    assert_eq!(
        bundle.remaining_calls,
        ctx.registry.remaining_calls(&lease_id)
    );
    assert_eq!(bundle.locked_balance, balance);
    assert_eq!(
        bundle.locked_balance,
        ctx.registry.locked_balance(&lease_id)
    );
    match settlement_state {
        Some(state) => {
            let settlement = ctx.registry.get_settlement(&lease_id);
            assert_eq!(settlement.state, state);
            assert_eq!(bundle.settlement, crate::BundleSettlement::Some(settlement));
        }
        None => {
            assert_eq!(
                ctx.registry.try_get_settlement(&lease_id),
                Err(Ok(Error::SettlementNotFound))
            );
            assert_eq!(bundle.settlement, crate::BundleSettlement::None);
        }
    }
}

#[test]
fn test_lease_bundle_matches_individual_views_across_lifecycle() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &MAX_PROTOCOL_FEE_BPS, &Some(recipient));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let revoked = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // The bundle is permissionless, even with auth mocking disabled.
    env.set_auths(&[]);
    assert_lease_bundle(
        &env,
        &ctx,
        lease_id,
        LeaseStatus::Active,
        10,
        RATE * 10,
        None,
    );
    assert_eq!(
        ctx.registry.try_get_lease_bundle(&999),
        Err(Ok(Error::LeaseNotFound))
    );
    env.ledger().set_timestamp(1_100);
    assert_lease_bundle(
        &env,
        &ctx,
        lease_id,
        LeaseStatus::Expired,
        0,
        RATE * 10,
        None,
    );

    env.mock_all_auths();
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    // Match the established locked_balance view's net payout + refund (the
    // separately stored fee is deliberately not part of its return value).
    let locked = RATE * 10 - RATE * 6 / 10;
    assert_lease_bundle(
        &env,
        &ctx,
        lease_id,
        LeaseStatus::Settled,
        0,
        locked,
        Some(SettlementState::Pending),
    );
    ctx.registry.challenge_settlement(
        &ctx.consumer,
        &lease_id,
        &BytesN::from_array(&env, &[1; 32]),
    );
    assert_lease_bundle(
        &env,
        &ctx,
        lease_id,
        LeaseStatus::Settled,
        0,
        locked,
        Some(SettlementState::Challenged),
    );
    ctx.registry
        .resolve_challenge(&ctx.admin, &lease_id, &false);
    assert_lease_bundle(
        &env,
        &ctx,
        lease_id,
        LeaseStatus::Settled,
        0,
        0,
        Some(SettlementState::Finalized),
    );

    env.ledger().set_timestamp(1_100 + GRACE + 1);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &revoked);
    assert_lease_bundle(&env, &ctx, revoked, LeaseStatus::Revoked, 0, 0, None);
}

#[test]
fn test_lease_bundle_never_bumps_pending_settlement_or_fee_ttl() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &MAX_PROTOCOL_FEE_BPS, &Some(recipient));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);

    let registry_id = ctx.registry_id();
    let lease_key = DataKey::Lease(lease_id);
    let settlement_key = DataKey::Settlement(lease_id);
    let fee_key = DataKey::SettlementFee(lease_id);
    // A persisted settlement can outlive a short lease's normal TTL. Align the
    // lease horizon in this fixture to probe the bundle at the settlement's
    // actual bump threshold without archiving the lease first.
    env.as_contract(&registry_id, || {
        env.storage()
            .persistent()
            .extend_ttl(&lease_key, LEDGER_BUMP_EXTEND, LEDGER_BUMP_EXTEND);
    });
    advance_until_bump_is_due(&env, LEDGER_BUMP_EXTEND);
    let keys = [lease_key, settlement_key, fee_key];
    let before = keys
        .each_ref()
        .map(|key| persistent_ttl(&env, &registry_id, key));
    assert!(before
        .iter()
        .all(|ttl| *ttl > 0 && *ttl < LEDGER_BUMP_THRESHOLD));
    let instance_before = instance_ttl(&env, &registry_id);
    let bundle = ctx.registry.get_lease_bundle(&lease_id);
    assert_eq!(last_invocation(&env), (0, 0, 0));
    assert_eq!(bundle.status, LeaseStatus::Settled);
    assert!(matches!(
        bundle.settlement,
        crate::BundleSettlement::Some(_)
    ));
    assert_eq!(
        keys.each_ref()
            .map(|key| persistent_ttl(&env, &registry_id, key)),
        before
    );
    assert_eq!(instance_ttl(&env, &registry_id), instance_before);
}

#[test]
fn test_lease_reads_never_extend_ttl() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // One lease per view, each read at the exact moment its own entry is due for
    // an extension. `lease_ttl_extend` is the policy that sized the entry, so
    // recomputing it here is what tells us when the bump would have fired.
    let views: [&str; 5] = [
        "get_lease",
        "lease_status",
        "is_lease_settleable",
        "remaining_calls",
        "locked_balance",
    ];
    for view in views {
        let lease_id = ctx
            .registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);
        let horizon = storage::lease_ttl_extend(&env, &ctx.registry.get_lease(&lease_id));
        advance_until_bump_is_due(&env, horizon);

        match view {
            "get_lease" => {
                ctx.registry.get_lease(&lease_id);
            }
            "lease_status" => {
                ctx.registry.lease_status(&lease_id);
            }
            "is_lease_settleable" => {
                ctx.registry.is_lease_settleable(&lease_id);
            }
            "remaining_calls" => {
                ctx.registry.remaining_calls(&lease_id);
            }
            _ => {
                ctx.registry.locked_balance(&lease_id);
            }
        }

        let (bumps, writes, rent) = last_invocation(&env);
        assert_eq!(bumps, 0, "{view} extended a storage TTL");
        assert_eq!(writes, 0, "{view} wrote the ledger");
        assert_eq!(rent, 0, "{view} charged the caller rent");
    }
}

#[test]
fn test_revoked_lease_status_read_never_extends_the_marker() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    // The revoke gave the marker the same horizon it gave the lease entry, so
    // the two age together and a read has nothing to add. Advance to the moment
    // both are due for a bump — the only state in which an extending read costs
    // the caller anything — and read the view that consults the marker.
    let horizon = storage::lease_ttl_extend(&env, &ctx.registry.get_lease(&lease_id));
    advance_until_bump_is_due(&env, horizon);

    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);

    let (bumps, writes, rent) = last_invocation(&env);
    assert_eq!(bumps, 0, "lease_status extended the revocation marker");
    assert_eq!(writes, 0, "lease_status wrote the ledger");
    assert_eq!(rent, 0, "lease_status charged the caller rent");
}

#[test]
fn test_service_stats_read_never_extends_its_entry() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &4);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    // `record_settlement` is the only thing that sizes the stats entry's
    // horizon, so a read at the moment it is due for a bump is the case that
    // would show a read paying rent.
    advance_until_bump_is_due(&env, LEDGER_BUMP_EXTEND);
    let stats = ctx.registry.service_stats(&service_id);
    assert_eq!(stats.settled_calls, 4);

    let (bumps, writes, rent) = last_invocation(&env);
    assert_eq!(bumps, 0, "service_stats extended its own entry");
    assert_eq!(writes, 0, "service_stats wrote the ledger");
    assert_eq!(rent, 0, "service_stats charged the caller rent");
}

#[test]
fn test_service_read_never_extends_and_bump_service_does() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    advance_until_bump_is_due(&env, LEDGER_BUMP_EXTEND);

    ctx.registry.get_service(&service_id);
    let (bumps, writes, rent) = last_invocation(&env);
    assert_eq!(bumps, 0, "get_service extended a storage TTL");
    assert_eq!(writes, 0, "get_service wrote the ledger");
    assert_eq!(rent, 0, "get_service charged the caller rent");

    ctx.registry.bump_service(&service_id);
    let (bumps, _, _) = last_invocation(&env);
    assert_eq!(bumps, 1, "bump_service must pay for the extension");
}

#[test]
fn test_bump_service_rejects_an_unknown_service() {
    let env = Env::default();
    let ctx = setup(&env);

    // `extend_ttl` on a key that does not exist is a silent no-op, so the
    // caller would pay for a bump that keeps nothing alive.
    assert_eq!(
        ctx.registry.try_bump_service(&404),
        Err(Ok(Error::ServiceNotFound))
    );
}

#[test]
fn test_bump_services_extends_all_and_is_atomic_on_error() {
    let env = Env::default();
    let ctx = setup(&env);
    let s1 = register_default_service(&env, &ctx);
    let s2 = register_default_service(&env, &ctx);

    advance_until_bump_is_due(&env, LEDGER_BUMP_EXTEND);

    // Empty batch is rejected without writing.
    assert_eq!(
        ctx.registry.try_bump_services(&soroban_sdk::vec![&env]),
        Err(Ok(Error::InvalidBatchSize))
    );
    let (bumps, writes, _) = last_invocation(&env);
    assert_eq!(bumps, 0);
    assert_eq!(writes, 0);

    // Duplicate id rejects the whole batch without bumping s1.
    assert_eq!(
        ctx.registry
            .try_bump_services(&soroban_sdk::vec![&env, s1, s1]),
        Err(Ok(Error::DuplicateServiceId))
    );
    let (bumps, writes, _) = last_invocation(&env);
    assert_eq!(bumps, 0);
    assert_eq!(writes, 0);

    // Unknown id rejects the whole batch without bumping s1.
    assert_eq!(
        ctx.registry
            .try_bump_services(&soroban_sdk::vec![&env, s1, 404]),
        Err(Ok(Error::ServiceNotFound))
    );
    let (bumps, writes, _) = last_invocation(&env);
    assert_eq!(bumps, 0);
    assert_eq!(writes, 0);

    // Valid batch extends both services in one call.
    ctx.registry.bump_services(&soroban_sdk::vec![&env, s1, s2]);
    let (bumps, _, _) = last_invocation(&env);
    assert_eq!(bumps, 2, "bump_services must extend every service in batch");
}

#[test]
fn test_bump_services_enforces_max_batch_limit() {
    let env = Env::default();
    let ctx = setup(&env);

    let mut max_ids = soroban_sdk::Vec::new(&env);
    for _ in 0..crate::MAX_BUMP_BATCH {
        max_ids.push_back(register_default_service(&env, &ctx));
    }
    let extra_id = register_default_service(&env, &ctx);

    advance_until_bump_is_due(&env, LEDGER_BUMP_EXTEND);

    // One over the limit is rejected with zero bumps.
    let mut oversized = max_ids.clone();
    oversized.push_back(extra_id);
    assert_eq!(
        ctx.registry.try_bump_services(&oversized),
        Err(Ok(Error::InvalidBatchSize))
    );
    let (bumps, writes, _) = last_invocation(&env);
    assert_eq!(bumps, 0);
    assert_eq!(writes, 0);

    // Exactly MAX_BUMP_BATCH succeeds and bumps every service.
    ctx.registry.bump_services(&max_ids);
    let (bumps, _, _) = last_invocation(&env);
    assert_eq!(bumps, crate::MAX_BUMP_BATCH);
}

#[test]
fn test_service_limits_defaults_set_clear_and_quote_create_parity() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let delegate = Address::generate(&env);

    // Unset defaults are (0, 0) and allow leasing up to protocol caps.
    assert_eq!(
        ctx.registry.get_service_limits(&service_id),
        crate::ServiceLimits {
            max_calls: 0,
            max_duration_secs: 0,
        }
    );
    assert!(ctx
        .registry
        .try_quote_lease(&service_id, &500, &crate::MAX_LEASE_DURATION_SECS)
        .is_ok());

    // Non-provider cannot set limits.
    let outsider = Address::generate(&env);
    assert_eq!(
        ctx.registry
            .try_set_service_limits(&outsider, &service_id, &100, &3_600),
        Err(Ok(Error::Unauthorized))
    );

    // Protocol-wide max duration remains the hard ceiling.
    assert_eq!(
        ctx.registry.try_set_service_limits(
            &ctx.provider,
            &service_id,
            &100,
            &(crate::MAX_LEASE_DURATION_SECS + 1)
        ),
        Err(Ok(Error::DurationTooLong))
    );

    // Provider sets both limits; exact bounds succeed on quote, create_lease, and create_lease_for.
    ctx.registry
        .set_service_limits(&ctx.provider, &service_id, &50, &3_600);
    assert_eq!(
        ctx.registry.get_service_limits(&service_id),
        crate::ServiceLimits {
            max_calls: 50,
            max_duration_secs: 3_600,
        }
    );

    let quote = ctx.registry.quote_lease(&service_id, &50, &3_600);
    let l1 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &50, &3_600);
    assert_eq!(
        ctx.registry.get_lease(&l1).locked_deposit,
        quote.locked_deposit
    );
    let l2 = ctx
        .registry
        .create_lease_for(&delegate, &ctx.consumer, &service_id, &50, &3_600);
    assert_eq!(ctx.registry.get_lease(&l2).allocated_calls, 50);

    // Exceeding max_calls fails identically across quote_lease, create_lease, and create_lease_for.
    assert_eq!(
        ctx.registry.try_quote_lease(&service_id, &51, &3_600),
        Err(Ok(Error::ServiceLimitExceeded))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &51, &3_600),
        Err(Ok(Error::ServiceLimitExceeded))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &51, &3_600),
        Err(Ok(Error::ServiceLimitExceeded))
    );

    // Exceeding max_duration_secs fails identically across all three paths.
    assert_eq!(
        ctx.registry.try_quote_lease(&service_id, &50, &3_601),
        Err(Ok(Error::ServiceLimitExceeded))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &50, &3_601),
        Err(Ok(Error::ServiceLimitExceeded))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &50, &3_601),
        Err(Ok(Error::ServiceLimitExceeded))
    );

    // Protocol-wide cap still returns DurationTooLong even when a tighter service cap is set.
    assert_eq!(
        ctx.registry
            .try_quote_lease(&service_id, &10, &(crate::MAX_LEASE_DURATION_SECS + 1)),
        Err(Ok(Error::DurationTooLong))
    );

    // Setting max_calls = 0 leaves only max_duration_secs enforced.
    ctx.registry
        .set_service_limits(&ctx.provider, &service_id, &0, &3_600);
    assert!(ctx
        .registry
        .try_quote_lease(&service_id, &200, &3_600)
        .is_ok());
    assert_eq!(
        ctx.registry.try_quote_lease(&service_id, &200, &3_601),
        Err(Ok(Error::ServiceLimitExceeded))
    );

    // Clearing both limits (0, 0) restores protocol defaults.
    ctx.registry
        .set_service_limits(&ctx.provider, &service_id, &0, &0);
    assert_eq!(
        ctx.registry.get_service_limits(&service_id),
        crate::ServiceLimits {
            max_calls: 0,
            max_duration_secs: 0,
        }
    );
    assert!(ctx
        .registry
        .try_quote_lease(&service_id, &200, &crate::MAX_LEASE_DURATION_SECS)
        .is_ok());
}

#[test]
fn test_bump_lease_is_where_the_rent_lives() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    let horizon = storage::lease_ttl_extend(&env, &ctx.registry.get_lease(&lease_id));
    advance_until_bump_is_due(&env, horizon);

    ctx.registry.get_lease(&lease_id);
    let read = env.cost_estimate().fee();

    ctx.registry.bump_lease(&lease_id);
    let resources = env.cost_estimate().resources();
    let bump = env.cost_estimate().fee();

    // Precondition: an extension really was due at this ledger, otherwise the
    // comparison below compares two no-ops.
    assert_eq!(resources.persistent_entry_rent_bumps, 1);
    assert_eq!(read.persistent_entry_rent, 0);
    assert!(bump.persistent_entry_rent > 0);
    // Measured on this policy: the pure read is 113 stroops of instructions and
    // the bump is 48,798, of which 48,684 is the persistent rent for the horizon
    // it bought. The ratio is a floor, not a target: the rent half grows with the
    // lease term, so a tight bound here would only register a regression.
    assert!(
        bump.total > read.total * 50,
        "expected the bumping call to dominate a pure read, read={} bump={}",
        read.total,
        bump.total
    );
}

// ---------------------------------------------------------------------------
// Explicit lease bumping
// ---------------------------------------------------------------------------

#[test]
fn test_bump_lease_needs_no_authorization() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.registry.bump_lease(&lease_id);
    assert!(
        env.auths().is_empty(),
        "bump_lease demanded authorization: {:?}",
        env.auths()
    );

    // Control: settlement is authorized, so an empty list above is not the
    // host failing to record anything.
    env.ledger().set_timestamp(3_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    assert!(!env.auths().is_empty());
}

#[test]
fn test_bump_lease_rejects_an_unknown_lease() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry.try_bump_lease(&404),
        Err(Ok(Error::LeaseNotFound))
    );
}

#[test]
fn test_bump_lease_rejects_a_settled_lease() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    env.ledger().set_timestamp(3_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);

    // Its funds have moved; keeping the entry alive is pure state growth.
    assert_eq!(
        ctx.registry.try_bump_lease(&lease_id),
        Err(Ok(Error::LeaseAlreadySettled))
    );
}

#[test]
fn test_bump_lease_cannot_shorten_a_live_lease() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    // Twenty days rather than the maximum, so the entry's horizon stays inside
    // the instance entry's own thirty-day horizon: past that the host starts
    // reviving the instance too and the bump count stops meaning one thing.
    const TERM: u64 = 20 * 24 * 60 * 60;
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &TERM);

    let lease = ctx.registry.get_lease(&lease_id);
    let horizon = storage::lease_ttl_extend(&env, &lease);
    assert_eq!(horizon, 380_160);

    // Age the lease far past its grace window. The policy now asks for about two
    // days, which is much less than the horizon the entry already holds.
    env.ledger()
        .set_timestamp(lease.expires_at + 10 * 365 * 24 * 60 * 60);
    ctx.registry.bump_lease(&lease_id);
    let (bumps, writes, _) = last_invocation(&env);
    assert_eq!(bumps, 0);
    assert_eq!(writes, 0, "a bump that lowered the TTL would rewrite it");

    // And the long horizon survived the short ask: just inside it, an extension
    // is still due on an entry that is alive rather than resurrected. Had the
    // bump shortened the horizon, the entry would be past its lifetime here and
    // the host would pay to bring it back.
    advance_until_bump_is_due(&env, horizon);
    ctx.registry.bump_lease(&lease_id);
    let (bumps, writes, _) = last_invocation(&env);
    assert_eq!(bumps, 1, "the entry should still be live and due to extend");
    assert_eq!(writes, 0, "the entry should not have needed restoring");
}

// ---------------------------------------------------------------------------
// Lease TTL clamp
// ---------------------------------------------------------------------------

/// A lease whose only TTL-relevant field is `expires_at`.
fn lease_expiring_at(env: &Env, expires_at: u64) -> Lease {
    Lease {
        lease_id: 1,
        service_id: 1,
        consumer: Address::generate(env),
        allocated_calls: 1,
        used_calls: 0,
        created_at: 0,
        expires_at,
        locked_deposit: RATE,
        settled: false,
        reference_hash: BytesN::from_array(env, &[0u8; 32]),
    }
}

#[test]
fn test_ttl_ceiling_is_named_and_below_the_network_limit() {
    let env = Env::default();

    // ~90 days at five-second ledgers.
    assert_eq!(MAX_ENTRY_TTL_LEDGERS, 1_555_200);
    assert!(
        MAX_ENTRY_TTL_LEDGERS < env.storage().max_ttl(),
        "the contract ceiling must sit under the network's maxEntryTtl"
    );
    // That the ceiling also sits above the longest lease any caller can create
    // is pinned at runtime by `test_longest_lease_is_below_the_clamp`.
}

#[test]
fn test_longest_lease_is_below_the_clamp() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);

    let lease = lease_expiring_at(&env, 1_000 + MAX_LEASE_DURATION_SECS);
    let ask = storage::lease_ttl_extend(&env, &lease);

    // 30-day term + 24h grace + a one-day buffer, at five-second ledgers.
    assert_eq!(ask, 552_960);
    assert!(
        ask < MAX_ENTRY_TTL_LEDGERS,
        "the clamp must never truncate a lease the contract itself issued"
    );
}

#[test]
fn test_lease_ttl_ask_floors_once_the_grace_window_is_past() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);

    // A timestamp far past expiry: the remaining term saturates at zero, so the
    // ask is the grace window plus the buffer, and never goes negative.
    let lease = lease_expiring_at(&env, 1_000);
    assert_eq!(storage::lease_ttl_extend(&env, &lease), 34_560);

    let long_past = lease_expiring_at(&env, 0);
    assert_eq!(
        storage::lease_ttl_extend(&env, &long_past),
        storage::lease_ttl_extend(&env, &lease)
    );
}

#[test]
fn test_lease_ttl_ask_is_clamped_for_an_unreachable_horizon() {
    let env = Env::default();

    let lease = lease_expiring_at(&env, u64::MAX);
    assert_eq!(
        storage::lease_ttl_extend(&env, &lease),
        MAX_ENTRY_TTL_LEDGERS
    );
}

#[test]
fn test_lease_ttl_ask_follows_a_lowered_network_max_entry_ttl() {
    let env = Env::default();
    env.ledger().set_max_entry_ttl(100_000);

    let lease = lease_expiring_at(&env, u64::MAX);
    let ask = storage::lease_ttl_extend(&env, &lease);

    assert!(
        ask < MAX_ENTRY_TTL_LEDGERS,
        "the contract ceiling must yield to a lower network cap"
    );
    assert_eq!(ask, env.storage().max_ttl());
}

// ---------------------------------------------------------------------------
// Consumer challenge window
// ---------------------------------------------------------------------------

const WINDOW: u64 = CHALLENGE_WINDOW_SECS;

fn evidence_hash(env: &Env) -> BytesN<32> {
    BytesN::from_array(env, &[3u8; 32])
}

/// Create a 10-call lease and propose a 6-call settlement after expiry.
fn lease_with_proposed_settlement(env: &Env, ctx: &Ctx) -> u64 {
    env.ledger().set_timestamp(1_000);
    let service_id = register_default_service(env, ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    lease_id
}

/// Create `count` leases on one service and propose a settlement for each,
/// leaving ledger time at the proposal moment. Returns the lease ids.
fn proposed_settlements(env: &Env, ctx: &Ctx, service_id: u64, count: u32) -> Vec<u64> {
    let mut ids = Vec::new(env);
    for _ in 0..count {
        let lease_id = ctx
            .registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);
        ids.push_back(lease_id);
    }
    env.ledger().set_timestamp(4_601);
    for lease_id in ids.iter() {
        ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    }
    ids
}

#[test]
fn test_finalize_settlements_batch_pays_every_lease_and_emits_each_event() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let ids = proposed_settlements(&env, &ctx, service_id, 3);

    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlements(&ids);
    // Snapshot before any read call overwrites the last-invocation buffer.
    let emitted = env.events().all().filter_by_contract(&ctx.registry_id());

    // One lease_settled event per lease, in batch order.
    let mut expected = Vec::new(&env);
    for lease_id in ids.iter() {
        let event = LeaseSettled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 6,
            payout: RATE * 6,
            protocol_fee: 0,
            refund: RATE * 4,
        };
        expected.push_back((ctx.registry_id(), event.topics(&env), event.data(&env)));
        assert_eq!(
            ctx.registry.get_settlement(&lease_id).state,
            SettlementState::Finalized
        );
        assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
    }
    assert_eq!(emitted, expected);

    // Conservation: every escrowed stroop left the registry exactly once.
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 18);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 18);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    let stats = ctx.registry.service_stats(&service_id);
    assert_eq!(stats.settled_leases, 3);
    assert_eq!(stats.settled_calls, 18);
    assert_eq!(stats.total_payout, RATE * 18);

    // Re-running the batch cannot pay twice.
    assert_eq!(
        ctx.registry.try_finalize_settlements(&ids),
        Err(Ok(Error::SettlementFinalized))
    );
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 18);
}

#[test]
fn test_finalize_settlements_validates_every_id_before_moving_funds() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let ids = proposed_settlements(&env, &ctx, service_id, 2);
    let (a, b) = (ids.get(0).unwrap(), ids.get(1).unwrap());
    // Challenge b so it is invalid even after its window would have closed.
    ctx.registry
        .challenge_settlement(&ctx.consumer, &b, &endpoint_hash(&env));

    // Still inside the window: a alone is not finalizable yet.
    assert_eq!(
        ctx.registry
            .try_finalize_settlements(&Vec::from_array(&env, [a])),
        Err(Ok(Error::ChallengeWindowStillOpen))
    );

    env.ledger().set_timestamp(4_601 + WINDOW);
    for (batch, error) in [
        (Vec::new(&env), Error::InvalidBatchSize),
        (
            Vec::from_array(&env, [a; crate::MAX_FINALIZE_BATCH as usize + 1]),
            Error::InvalidBatchSize,
        ),
        (Vec::from_array(&env, [a, a]), Error::DuplicateLeaseId),
        (Vec::from_array(&env, [a, b]), Error::SettlementChallenged),
        (Vec::from_array(&env, [a, 999]), Error::SettlementNotFound),
    ] {
        assert_eq!(
            ctx.registry.try_finalize_settlements(&batch),
            Err(Ok(error))
        );
        // All-or-nothing: the valid prefix was not paid.
        assert_eq!(
            ctx.registry.get_settlement(&a).state,
            SettlementState::Pending
        );
        assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 20);
        assert_eq!(ctx.token.balance(&ctx.provider), 0);
    }

    // The valid lease still finalizes on its own afterwards.
    ctx.registry
        .finalize_settlements(&Vec::from_array(&env, [a]));
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
}

#[test]
fn test_finalize_settlements_accepts_maximum_batch() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let ids = proposed_settlements(&env, &ctx, service_id, crate::MAX_FINALIZE_BATCH);

    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlements(&ids);

    assert_eq!(
        env.events().all().events().len() as u32,
        crate::MAX_FINALIZE_BATCH
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(
        ctx.token.balance(&ctx.provider),
        RATE * 6 * i128::from(crate::MAX_FINALIZE_BATCH)
    );
}

#[test]
fn test_no_challenge_fast_path() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);

    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.state, SettlementState::Pending);
    assert_eq!(settlement.verified_calls, 6);
    assert_eq!(settlement.payout, RATE * 6);
    assert_eq!(settlement.refund, RATE * 4);
    assert_eq!(settlement.proposed_at, 4_601);
    assert_eq!(settlement.challengeable_until, 4_601 + WINDOW);
    assert_eq!(
        settlement.challenge_evidence,
        BytesN::from_array(&env, &[0u8; 32])
    );
    assert_eq!(settlement.challenged_at, 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), RATE * 10);

    // One second before the boundary the payout is still locked.
    env.ledger().set_timestamp(4_601 + WINDOW - 1);
    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::ChallengeWindowStillOpen))
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);

    // At the exact boundary finalization succeeds without a challenge.
    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);

    assert_eq!(
        ctx.registry.get_settlement(&lease_id).state,
        SettlementState::Finalized
    );
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 4
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_challenge_window_boundary() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);

    // The last second of the window accepts a challenge.
    env.ledger().set_timestamp(4_601 + WINDOW - 1);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));
    assert_eq!(
        ctx.registry.get_settlement(&lease_id).state,
        SettlementState::Challenged
    );

    // Withdrawing before the boundary re-opens the normal finalize path.
    ctx.registry.cancel_challenge(&ctx.consumer, &lease_id);

    // At the boundary the window is closed: no new challenge can be filed.
    env.ledger().set_timestamp(4_601 + WINDOW);
    assert_eq!(
        ctx.registry
            .try_challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env)),
        Err(Ok(Error::ChallengeWindowClosed))
    );
    ctx.registry.finalize_settlement(&lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
}

#[test]
fn test_finalize_settlement_after_cancel_challenge_at_window_boundary() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);
    let proposal = ctx.registry.get_settlement(&lease_id);
    assert_eq!(proposal.payout, RATE * 6);
    assert_eq!(proposal.refund, RATE * 4);

    env.ledger().set_timestamp(4_601 + 100);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));
    ctx.registry.cancel_challenge(&ctx.consumer, &lease_id);

    let after_cancel = ctx.registry.get_settlement(&lease_id);
    assert_eq!(after_cancel.state, SettlementState::Pending);
    assert_eq!(after_cancel.challengeable_until, 4_601 + WINDOW);

    // The original window still has time left, so the consumer can challenge
    // again and withdraw that challenge too.
    env.ledger().set_timestamp(4_601 + WINDOW - 1);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));
    assert_eq!(
        ctx.registry.get_settlement(&lease_id).state,
        SettlementState::Challenged
    );
    ctx.registry.cancel_challenge(&ctx.consumer, &lease_id);
    assert_eq!(
        ctx.registry.get_settlement(&lease_id).state,
        SettlementState::Pending
    );

    // One second before the window closes finalization still fails.
    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::ChallengeWindowStillOpen))
    );
    assert_eq!(ctx.registry.locked_balance(&lease_id), RATE * 10);

    // At the boundary finalization succeeds and pays the original proposal.
    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);
    let finalized = ctx.registry.get_settlement(&lease_id);
    assert_eq!(finalized.state, SettlementState::Finalized);
    assert_eq!(finalized.payout, RATE * 6);
    assert_eq!(finalized.refund, RATE * 4);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 4
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_consumer_can_cancel_challenge() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);

    env.ledger().set_timestamp(4_601 + 100);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));

    assert_eq!(
        ctx.registry.try_cancel_challenge(&ctx.consumer, &lease_id),
        Ok(Ok(()))
    );

    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.state, SettlementState::Pending);
    assert_eq!(
        settlement.challenge_evidence,
        BytesN::from_array(&env, &[0u8; 32])
    );
    assert_eq!(settlement.challenged_at, 0);

    // Cancelling twice is rejected, and cancellation never pays early.
    assert_eq!(
        ctx.registry.try_cancel_challenge(&ctx.consumer, &lease_id),
        Err(Ok(Error::NoActiveChallenge))
    );
    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::ChallengeWindowStillOpen))
    );

    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 4
    );
}

#[test]
fn test_challenge_requires_consumer_and_valid_evidence() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);
    let impostor = Address::generate(&env);

    assert_eq!(
        ctx.registry
            .try_challenge_settlement(&impostor, &lease_id, &evidence_hash(&env)),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_challenge_settlement(
            &ctx.consumer,
            &lease_id,
            &BytesN::from_array(&env, &[0u8; 32])
        ),
        Err(Ok(Error::InvalidEvidence))
    );

    // A lease with no proposal has nothing to challenge.
    let other_service = register_default_service(&env, &ctx);
    let other_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &other_service, &10, &3_600);
    assert_eq!(
        ctx.registry
            .try_challenge_settlement(&ctx.consumer, &other_lease, &evidence_hash(&env)),
        Err(Ok(Error::SettlementNotFound))
    );
}

#[test]
fn test_active_challenge_blocks_finalization() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);

    env.ledger().set_timestamp(4_601 + 100);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));

    // A second challenge is rejected, and the payout cannot be released.
    assert_eq!(
        ctx.registry
            .try_challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env)),
        Err(Ok(Error::SettlementChallenged))
    );

    env.ledger().set_timestamp(4_601 + WINDOW);
    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::SettlementChallenged))
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);

    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.challenge_evidence, evidence_hash(&env));
    assert_eq!(settlement.challenged_at, 4_601 + 100);
}

#[test]
fn test_admin_can_uphold_challenge() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);

    env.ledger().set_timestamp(4_601 + 100);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));

    // Resolution can happen inside the window; it does not have to wait.
    ctx.registry.resolve_challenge(&ctx.admin, &lease_id, &true);

    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.state, SettlementState::Finalized);
    assert_eq!(settlement.payout, 0);
    assert_eq!(settlement.refund, RATE * 10);

    // The consumer is made whole; the provider earns nothing.
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);

    assert_eq!(
        ctx.registry.try_finalize_settlement(&lease_id),
        Err(Ok(Error::SettlementFinalized))
    );
}

#[test]
fn test_admin_can_reject_challenge() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);

    env.ledger().set_timestamp(4_601 + 100);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));
    ctx.registry
        .resolve_challenge(&ctx.admin, &lease_id, &false);

    // The provider's original proposal is released unchanged.
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 4
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_admin_can_resolve_challenge_after_window_closes() {
    for upheld in [true, false] {
        let env = Env::default();
        let ctx = setup(&env);
        let lease_id = lease_with_proposed_settlement(&env, &ctx);
        let settlement = ctx.registry.get_settlement(&lease_id);

        env.ledger().set_timestamp(4_601 + 100);
        ctx.registry
            .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));
        env.ledger()
            .set_timestamp(settlement.challengeable_until + 1);

        // A keeper cannot release a challenged split after the deadline.
        assert_eq!(
            ctx.registry.try_finalize_settlement(&lease_id),
            Err(Ok(Error::SettlementChallenged))
        );
        assert!(env.events().all().events().is_empty());
        assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
        assert_eq!(ctx.token.balance(&ctx.provider), 0);
        assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);

        ctx.registry
            .resolve_challenge(&ctx.admin, &lease_id, &upheld);
        assert_eq!(
            ctx.registry.get_settlement(&lease_id).state,
            SettlementState::Finalized
        );
        assert_eq!(ctx.registry.locked_balance(&lease_id), 0);
        assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

        if upheld {
            assert_eq!(ctx.token.balance(&ctx.provider), 0);
            assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
        } else {
            assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
            assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 6);
        }
    }
}

#[test]
fn test_resolution_is_admin_only_and_needs_a_challenge() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);
    let impostor = Address::generate(&env);

    // No challenge yet: nothing to resolve.
    assert_eq!(
        ctx.registry
            .try_resolve_challenge(&ctx.admin, &lease_id, &true),
        Err(Ok(Error::NoActiveChallenge))
    );

    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));
    assert_eq!(
        ctx.registry
            .try_resolve_challenge(&impostor, &lease_id, &true),
        Err(Ok(Error::Unauthorized))
    );

    // A non-consumer cannot cancel either.
    assert_eq!(
        ctx.registry.try_cancel_challenge(&impostor, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
}

#[test]
fn test_challenge_events() {
    let env = Env::default();
    let ctx = setup(&env);
    let lease_id = lease_with_proposed_settlement(&env, &ctx);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseSettlementProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            verified_calls: 6,
            payout: RATE * 6,
            refund: RATE * 4,
            challengeable_until: 4_601 + WINDOW,
        },
    );

    env.ledger().set_timestamp(4_601 + 100);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseChallenged {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
            evidence_hash: evidence_hash(&env),
        },
    );

    ctx.registry.cancel_challenge(&ctx.consumer, &lease_id);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseChallengeCancelled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
        },
    );

    // Resolution emits the resolution event followed by the payout event.
    ctx.registry
        .challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env));
    ctx.registry
        .resolve_challenge(&ctx.admin, &lease_id, &false);

    let resolved = LeaseChallengeResolved {
        schema_version: EVENT_SCHEMA_VERSION,
        lease_id,
        admin: ctx.admin.clone(),
        upheld: false,
    };
    let settled = LeaseSettled {
        schema_version: EVENT_SCHEMA_VERSION,
        lease_id,
        provider: ctx.provider.clone(),
        verified_calls: 6,
        payout: RATE * 6,
        protocol_fee: 0,
        refund: RATE * 4,
    };
    let expected = Vec::from_array(
        &env,
        [
            (
                ctx.registry_id(),
                resolved.topics(&env),
                resolved.data(&env),
            ),
            (ctx.registry_id(), settled.topics(&env), settled.data(&env)),
        ],
    );
    assert_eq!(env.events().all(), expected);
}

// ---------------------------------------------------------------------------
// Early consumer cancellation
// ---------------------------------------------------------------------------

#[test]
fn test_early_cancel_with_provider_consent() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCancellationRequested {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
        },
    );

    // The request alone moves nothing.
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);

    // The provider consent reports 4 served calls; the other 6 are refunded.
    env.ledger().set_timestamp(1_500);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &lease_id, &4);

    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 6
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.used_calls, 4);
    assert!(lease.settled);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 0);

    // The lease is finished: it cannot be approved, settled or revoked again.
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &lease_id, &4),
        Err(Ok(Error::LeaseAlreadySettled))
    );
    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &4),
        Err(Ok(Error::LeaseAlreadySettled))
    );
}

#[test]
fn test_early_cancel_conservation() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    // Zero calls served: the entire deposit comes back.
    let unused_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry
        .request_early_cancel(&ctx.consumer, &unused_lease);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &unused_lease, &0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.provider), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    // Every call served: no refund, and the provider receives the full deposit.
    let used_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry
        .request_early_cancel(&ctx.consumer, &used_lease);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &used_lease, &10);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_provider_can_refuse_early_cancel() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    ctx.registry.reject_early_cancel(&ctx.provider, &lease_id);

    // The request is gone, so consent can no longer release funds.
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &lease_id, &2),
        Err(Ok(Error::CancellationNotRequested))
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);

    // The lease is untouched and still settles normally at expiry.
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &3);
    env.ledger().set_timestamp(4_601 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 3);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 10 + RATE * 7
    );
}

#[test]
fn test_early_cancel_requires_consent_and_ownership() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let impostor = Address::generate(&env);

    // Only the consumer may request cancellation.
    assert_eq!(
        ctx.registry.try_request_early_cancel(&impostor, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_request_early_cancel(&ctx.provider, &lease_id),
        Err(Ok(Error::Unauthorized))
    );

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);

    // One pending request at a time.
    assert_eq!(
        ctx.registry
            .try_request_early_cancel(&ctx.consumer, &lease_id),
        Err(Ok(Error::CancellationAlreadyRequested))
    );

    // Only the owning provider may approve or reject.
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&impostor, &lease_id, &1),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.consumer, &lease_id, &1),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_reject_early_cancel(&impostor, &lease_id),
        Err(Ok(Error::Unauthorized))
    );

    // Approval without a request is rejected even for the real provider.
    let other_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &other_lease, &1),
        Err(Ok(Error::CancellationNotRequested))
    );
    assert_eq!(
        ctx.registry
            .try_reject_early_cancel(&ctx.provider, &other_lease),
        Err(Ok(Error::CancellationNotRequested))
    );
}

#[test]
fn test_consumer_can_withdraw_early_cancel() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let impostor = Address::generate(&env);

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);

    assert_eq!(
        ctx.registry.try_withdraw_early_cancel(&impostor, &lease_id),
        Err(Ok(Error::Unauthorized))
    );

    ctx.registry.withdraw_early_cancel(&ctx.consumer, &lease_id);

    assert_eq!(
        ctx.registry
            .try_withdraw_early_cancel(&ctx.consumer, &lease_id),
        Err(Ok(Error::CancellationNotRequested))
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &lease_id, &2),
        Err(Ok(Error::CancellationNotRequested))
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
}

#[test]
fn test_early_cancel_rejected_after_settlement() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // The consumer asked early, then the provider settled partially instead.
    env.ledger().set_timestamp(2_000);
    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &4);

    assert_eq!(
        ctx.registry
            .try_request_early_cancel(&ctx.consumer, &lease_id),
        Err(Ok(Error::LeaseAlreadySettled))
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &lease_id, &4),
        Err(Ok(Error::LeaseAlreadySettled))
    );

    // Settlement cleared the pending request; nothing stale is left behind.
    assert_eq!(
        ctx.registry
            .try_withdraw_early_cancel(&ctx.consumer, &lease_id),
        Err(Ok(Error::CancellationNotRequested))
    );
}

#[test]
fn test_early_cancel_after_expiry_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    let expired_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    env.ledger().set_timestamp(1_100);
    assert_eq!(
        ctx.registry
            .try_request_early_cancel(&ctx.consumer, &expired_lease),
        Err(Ok(Error::LeaseExpired))
    );

    // A request made before expiry can still be approved after the lease expires.
    let active_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    env.ledger().set_timestamp(1_199);
    ctx.registry
        .request_early_cancel(&ctx.consumer, &active_lease);
    env.ledger().set_timestamp(1_200);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &active_lease, &5);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 5);
}

#[test]
fn test_early_cancel_approved_after_expiry_resolves_the_revoke_race_once() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let expires_at = 1_100;

    let approved_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let revoked_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);

    // Both requests are filed before expiry.
    env.ledger().set_timestamp(expires_at - 1);
    ctx.registry
        .request_early_cancel(&ctx.consumer, &approved_lease);
    ctx.registry
        .request_early_cancel(&ctx.consumer, &revoked_lease);

    // After expiry but before the grace window elapses, revocation is rejected.
    env.ledger().set_timestamp(expires_at);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &approved_lease),
        Err(Ok(Error::RevokeWindowNotElapsed))
    );
    env.ledger().set_timestamp(expires_at + GRACE - 1);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &revoked_lease),
        Err(Ok(Error::RevokeWindowNotElapsed))
    );

    // At the grace boundary the provider approves the first lease. The payout
    // and refund match the stored rate and the reported calls, and the lease is
    // settled so the revoke path can no longer claim it.
    env.ledger().set_timestamp(expires_at + GRACE);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &approved_lease, &4);
    let approved = ctx.registry.get_lease(&approved_lease);
    assert_eq!(approved.used_calls, 4);
    assert!(approved.settled);
    assert_eq!(
        ctx.registry.lease_status(&approved_lease),
        LeaseStatus::Settled
    );
    assert_eq!(ctx.registry.locked_balance(&approved_lease), 0);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    // Both deposits left the consumer; only the approved lease refunded so far.
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        FUNDING - RATE * 20 + RATE * 6
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &approved_lease),
        Err(Ok(Error::LeaseAlreadySettled))
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &approved_lease, &4),
        Err(Ok(Error::LeaseAlreadySettled))
    );

    // On the second lease the consumer revokes first at the same boundary: the
    // full deposit returns and approval is refused, so the race resolves once.
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &revoked_lease);
    assert_eq!(
        ctx.registry.lease_status(&revoked_lease),
        LeaseStatus::Revoked
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &revoked_lease, &4),
        Err(Ok(Error::LeaseAlreadySettled))
    );
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 4);
}

#[test]
fn test_early_cancel_events() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCancellationRequested {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
        },
    );

    ctx.registry.reject_early_cancel(&ctx.provider, &lease_id);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCancellationRejected {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
        },
    );

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    ctx.registry.withdraw_early_cancel(&ctx.consumer, &lease_id);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCancellationWithdrawn {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
        },
    );

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &lease_id, &6);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseCancelled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            provider: ctx.provider.clone(),
            consumer: ctx.consumer.clone(),
            verified_calls: 6,
            payout: RATE * 6,
            refund: RATE * 4,
        },
    );
}

// ---------------------------------------------------------------------------
// Lease transfer
// ---------------------------------------------------------------------------

#[test]
fn test_transfer_moves_access_and_refund_right() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);

    ctx.registry
        .transfer_lease(&ctx.consumer, &lease_id, &new_consumer);

    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseTransferred {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: ctx.consumer.clone(),
            to: new_consumer.clone(),
        },
    );

    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, new_consumer);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 10);

    env.ledger().set_timestamp(4_600 + GRACE);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
    ctx.registry.revoke_expired_lease(&new_consumer, &lease_id);
    assert_eq!(ctx.token.balance(&new_consumer), RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
}

#[test]
fn test_transfer_clears_pending_early_cancel_request() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    ctx.registry
        .transfer_lease(&ctx.consumer, &lease_id, &new_consumer);

    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, new_consumer);
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &lease_id, &2),
        Err(Ok(Error::CancellationNotRequested))
    );
    assert!(env.events().all().events().is_empty());
    assert_eq!(
        ctx.registry
            .try_reject_early_cancel(&ctx.provider, &lease_id),
        Err(Ok(Error::CancellationNotRequested))
    );
    assert!(env.events().all().events().is_empty());
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Active);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);

    ctx.registry.request_early_cancel(&new_consumer, &lease_id);
    assert_eq!(
        ctx.registry
            .try_request_early_cancel(&ctx.consumer, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
}

#[test]
fn test_settlement_after_transfer_pays_new_consumer() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);

    ctx.registry
        .transfer_lease(&ctx.consumer, &lease_id, &new_consumer);

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    env.ledger().set_timestamp(4_601 + WINDOW);
    ctx.registry.finalize_settlement(&lease_id);

    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 6);
    assert_eq!(ctx.token.balance(&new_consumer), RATE * 4);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    let lease = ctx.registry.get_lease(&lease_id);
    assert_eq!(lease.used_calls, 6);
    assert_eq!(lease.consumer, new_consumer);
    assert!(lease.settled);
}

#[test]
fn test_transfer_requires_the_current_consumer() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let impostor = Address::generate(&env);
    let target = Address::generate(&env);

    assert_eq!(
        ctx.registry
            .try_transfer_lease(&impostor, &lease_id, &target),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_transfer_lease(&ctx.provider, &lease_id, &target),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_transfer_lease(&ctx.consumer, &lease_id, &ctx.consumer),
        Err(Ok(Error::InvalidConsumer))
    );

    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, ctx.consumer);
}

#[test]
fn test_settled_lease_cannot_be_transferred() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let target = Address::generate(&env);

    let settled_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry
        .settle_lease(&ctx.provider, &settled_lease, &10);
    assert_eq!(
        ctx.registry
            .try_transfer_lease(&ctx.consumer, &settled_lease, &target),
        Err(Ok(Error::LeaseNotTransferable))
    );

    let revoked_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &revoked_lease);
    assert_eq!(
        ctx.registry
            .try_transfer_lease(&ctx.consumer, &revoked_lease, &target),
        Err(Ok(Error::LeaseNotTransferable))
    );
}

#[test]
fn test_transfer_after_expiry_moves_refund_right() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let new_consumer = Address::generate(&env);

    env.ledger().set_timestamp(1_100);
    ctx.registry
        .transfer_lease(&ctx.consumer, &lease_id, &new_consumer);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 0);

    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry.revoke_expired_lease(&new_consumer, &lease_id);
    assert_eq!(ctx.token.balance(&new_consumer), RATE * 10);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 10);
}

#[test]
fn test_transfer_during_challenge_window_is_blocked() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);

    ctx.registry
        .transfer_lease(&ctx.consumer, &lease_id, &new_consumer);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);

    assert_eq!(
        ctx.registry
            .try_transfer_lease(&new_consumer, &lease_id, &ctx.consumer),
        Err(Ok(Error::LeaseNotTransferable))
    );
    assert_eq!(
        ctx.registry
            .try_challenge_settlement(&ctx.consumer, &lease_id, &evidence_hash(&env)),
        Err(Ok(Error::Unauthorized))
    );
    ctx.registry
        .challenge_settlement(&new_consumer, &lease_id, &evidence_hash(&env));
    assert_eq!(
        ctx.registry.get_settlement(&lease_id).state,
        SettlementState::Challenged
    );
}

#[test]
fn test_propose_and_accept_lease_transfer_moves_ownership() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);

    let expires_at = ctx
        .registry
        .propose_lease_transfer(&ctx.consumer, &lease_id, &new_consumer);
    assert_eq!(expires_at, 1_000 + LEASE_TRANSFER_WINDOW_SECS);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseTransferProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: ctx.consumer.clone(),
            to: new_consumer.clone(),
            expires_at,
        },
    );

    // The proposal changes nothing: the current consumer still owns and can
    // use the lease.
    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, ctx.consumer);
    assert_eq!(ctx.registry.remaining_calls(&lease_id), 10);
    assert_eq!(
        ctx.registry.get_pending_lease_transfer(&lease_id),
        Some(PendingLeaseTransfer {
            lease_id,
            from: ctx.consumer.clone(),
            new_consumer: new_consumer.clone(),
            proposed_at: 1_000,
            expires_at,
        })
    );

    ctx.registry.accept_lease_transfer(&new_consumer, &lease_id);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseTransferAccepted {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: ctx.consumer.clone(),
            to: new_consumer.clone(),
        },
    );
    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, new_consumer);
    assert_eq!(ctx.registry.get_pending_lease_transfer(&lease_id), None);

    env.ledger().set_timestamp(4_600 + GRACE);
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
    ctx.registry.revoke_expired_lease(&new_consumer, &lease_id);
    assert_eq!(ctx.token.balance(&new_consumer), RATE * 10);
}

#[test]
fn test_lease_transfer_proposal_only_recipient_can_accept() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);
    let attacker = Address::generate(&env);

    ctx.registry
        .propose_lease_transfer(&ctx.consumer, &lease_id, &new_consumer);

    assert_eq!(
        ctx.registry.try_accept_lease_transfer(&attacker, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_accept_lease_transfer(&ctx.consumer, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, ctx.consumer);
    assert!(ctx.registry.get_pending_lease_transfer(&lease_id).is_some());
}

#[test]
fn test_lease_transfer_proposal_expires() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);

    let expires_at = ctx
        .registry
        .propose_lease_transfer(&ctx.consumer, &lease_id, &new_consumer);
    env.ledger().set_timestamp(expires_at);
    assert_eq!(
        ctx.registry
            .try_accept_lease_transfer(&new_consumer, &lease_id),
        Err(Ok(Error::LeaseTransferExpired))
    );
    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, ctx.consumer);
    assert!(ctx.registry.get_pending_lease_transfer(&lease_id).is_some());

    ctx.registry.cancel_lease_transfer(&ctx.consumer, &lease_id);
    assert_eq!(ctx.registry.get_pending_lease_transfer(&lease_id), None);
}

#[test]
fn test_current_consumer_can_cancel_pending_lease_transfer() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);
    let attacker = Address::generate(&env);

    ctx.registry
        .propose_lease_transfer(&ctx.consumer, &lease_id, &new_consumer);

    assert_eq!(
        ctx.registry.try_cancel_lease_transfer(&attacker, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_cancel_lease_transfer(&new_consumer, &lease_id),
        Err(Ok(Error::Unauthorized))
    );

    ctx.registry.cancel_lease_transfer(&ctx.consumer, &lease_id);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &LeaseTransferCanceled {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            from: ctx.consumer.clone(),
            to: new_consumer.clone(),
        },
    );
    assert_eq!(ctx.registry.get_pending_lease_transfer(&lease_id), None);
    assert_eq!(
        ctx.registry
            .try_accept_lease_transfer(&new_consumer, &lease_id),
        Err(Ok(Error::NoPendingLeaseTransfer))
    );
    assert_eq!(
        ctx.registry
            .try_cancel_lease_transfer(&ctx.consumer, &lease_id),
        Err(Ok(Error::NoPendingLeaseTransfer))
    );
    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, ctx.consumer);
}

#[test]
fn test_new_lease_transfer_proposal_replaces_previous() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let first = Address::generate(&env);
    let second = Address::generate(&env);

    ctx.registry
        .propose_lease_transfer(&ctx.consumer, &lease_id, &first);
    env.ledger().set_timestamp(2_000);
    let expires_at = ctx
        .registry
        .propose_lease_transfer(&ctx.consumer, &lease_id, &second);
    assert_eq!(expires_at, 2_000 + LEASE_TRANSFER_WINDOW_SECS);
    assert_eq!(
        ctx.registry
            .get_pending_lease_transfer(&lease_id)
            .unwrap()
            .new_consumer,
        second
    );

    assert_eq!(
        ctx.registry.try_accept_lease_transfer(&first, &lease_id),
        Err(Ok(Error::Unauthorized))
    );
    ctx.registry.accept_lease_transfer(&second, &lease_id);
    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, second);
}

#[test]
fn test_accepted_lease_transfer_cannot_be_replayed() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let new_consumer = Address::generate(&env);

    ctx.registry
        .propose_lease_transfer(&ctx.consumer, &lease_id, &new_consumer);
    ctx.registry.accept_lease_transfer(&new_consumer, &lease_id);

    assert_eq!(
        ctx.registry
            .try_accept_lease_transfer(&new_consumer, &lease_id),
        Err(Ok(Error::NoPendingLeaseTransfer))
    );
    assert_eq!(ctx.registry.get_lease(&lease_id).consumer, new_consumer);
}

#[test]
fn test_settlement_and_revocation_clear_pending_lease_transfer() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let settled_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let revoked_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let target = Address::generate(&env);

    ctx.registry
        .propose_lease_transfer(&ctx.consumer, &settled_lease, &target);
    ctx.registry
        .propose_lease_transfer(&ctx.consumer, &revoked_lease, &target);

    // The lease is still the consumer's, so the provider can settle it; the
    // pending transfer is cleared and can no longer be accepted.
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &settled_lease, &4);
    assert_eq!(
        ctx.registry.get_pending_lease_transfer(&settled_lease),
        None
    );
    assert_eq!(
        ctx.registry
            .try_accept_lease_transfer(&target, &settled_lease),
        Err(Ok(Error::NoPendingLeaseTransfer))
    );

    // Revocation during a pending transfer leaves the proposal inert: the
    // settled lease rejects acceptance with LeaseNotTransferable, and the
    // consumer can still cancel the stale proposal.
    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &revoked_lease);
    assert!(ctx
        .registry
        .get_pending_lease_transfer(&revoked_lease)
        .is_some());
    assert_eq!(
        ctx.registry
            .try_accept_lease_transfer(&target, &revoked_lease),
        Err(Ok(Error::LeaseNotTransferable))
    );
    assert_eq!(
        ctx.registry.get_lease(&revoked_lease).consumer,
        ctx.consumer
    );
    ctx.registry
        .cancel_lease_transfer(&ctx.consumer, &revoked_lease);
    assert_eq!(
        ctx.registry.get_pending_lease_transfer(&revoked_lease),
        None
    );
}

#[test]
fn test_lease_transfer_proposal_rejects_invalid_targets() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let target = Address::generate(&env);

    assert_eq!(
        ctx.registry
            .try_propose_lease_transfer(&Address::generate(&env), &lease_id, &target),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_propose_lease_transfer(&ctx.consumer, &lease_id, &ctx.consumer),
        Err(Ok(Error::InvalidConsumer))
    );

    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    assert_eq!(
        ctx.registry
            .try_propose_lease_transfer(&ctx.consumer, &lease_id, &target),
        Err(Ok(Error::LeaseNotTransferable))
    );
}

// ---------------------------------------------------------------------------
// Id allocation, counters, exact-balance escrow and error ABI
// ---------------------------------------------------------------------------

#[test]
fn test_rejected_registration_does_not_consume_an_id() {
    let env = Env::default();
    let ctx = setup(&env);

    // `register_service` validates the rate before `next_service_id`, so a
    // rejected call must leave the counter exactly where it was.
    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &0, &endpoint_hash(&env)),
        Err(Ok(Error::InvalidRate))
    );
    assert_eq!(ctx.registry.service_count(), 0);

    // The next valid registration still receives the first id.
    let service_id = register_default_service(&env, &ctx);
    assert_eq!(service_id, 1);
    assert_eq!(ctx.registry.service_count(), 1);
}

#[test]
fn test_deposit_can_consume_the_consumers_entire_balance() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);

    // A fresh consumer funded with exactly the deposit and not one unit more.
    let calls: u32 = 10;
    let deposit = RATE * calls as i128;
    let consumer = Address::generate(&env);
    ctx.token.mint(&consumer, &deposit);
    assert_eq!(ctx.token.balance(&consumer), deposit);

    let lease_id = ctx
        .registry
        .create_lease(&consumer, &service_id, &calls, &3_600);

    // The whole balance moved into escrow: no implicit fee, no rounding.
    assert_eq!(ctx.token.balance(&consumer), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), deposit);
    assert_eq!(ctx.registry.get_lease(&lease_id).locked_deposit, deposit);

    // Settle a partial use after expiry; the consumer gets the unused
    // remainder back and nothing more.
    let used: u32 = 6;
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &used);
    finalize_after_challenge_window(&env, &ctx, &lease_id);

    let refund = RATE * (calls - used) as i128;
    assert_eq!(ctx.token.balance(&consumer), refund);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * used as i128);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_fresh_counters_start_at_zero_and_move_only_on_success() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);

    // Both views are part of the read interface before any mutation.
    assert_eq!(ctx.registry.service_count(), 0);
    assert_eq!(ctx.registry.lease_count(), 0);

    // A failed registration moves neither counter.
    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &0, &endpoint_hash(&env)),
        Err(Ok(Error::InvalidRate))
    );
    assert_eq!(ctx.registry.service_count(), 0);
    assert_eq!(ctx.registry.lease_count(), 0);

    // A successful registration moves only `service_count`.
    let service_id = register_default_service(&env, &ctx);
    assert_eq!(ctx.registry.service_count(), 1);
    assert_eq!(ctx.registry.lease_count(), 0);

    // A failed create moves neither counter.
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &0, &3_600),
        Err(Ok(Error::InvalidCalls))
    );
    assert_eq!(ctx.registry.service_count(), 1);
    assert_eq!(ctx.registry.lease_count(), 0);

    // A successful create moves only `lease_count`.
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    assert_eq!(ctx.registry.service_count(), 1);
    assert_eq!(ctx.registry.lease_count(), 1);
}

/// Every published error code with the variant it names, in order. This is the
/// table in `docs/contract-reference.md`; the two must change together, and only
/// by appending.
const ERROR_ABI: [(u32, Error); 72] = [
    (1, Error::AlreadyInitialized),
    (2, Error::NotInitialized),
    (3, Error::Unauthorized),
    (4, Error::ServiceNotFound),
    (5, Error::ServiceInactive),
    (6, Error::LeaseNotFound),
    (7, Error::LeaseAlreadySettled),
    (8, Error::LeaseNotSettleable),
    (9, Error::LeaseNotExpired),
    (10, Error::RevokeWindowNotElapsed),
    (11, Error::InvalidCalls),
    (12, Error::InvalidDuration),
    (13, Error::InvalidRate),
    (14, Error::TokenNotSet),
    (15, Error::Overflow),
    (16, Error::DurationTooLong),
    (17, Error::DepositTooLarge),
    (18, Error::AttestorNotConfigured),
    (19, Error::AttestationRequired),
    (20, Error::AttestationMismatch),
    (21, Error::AttestationStale),
    (22, Error::NoPendingUpgrade),
    (23, Error::UpgradeDelayNotElapsed),
    (24, Error::InvalidLimit),
    (25, Error::CancellationNotRequested),
    (26, Error::CancellationAlreadyRequested),
    (27, Error::LeaseExpired),
    (28, Error::SettlementNotFound),
    (29, Error::SettlementFinalized),
    (30, Error::ChallengeWindowClosed),
    (31, Error::SettlementChallenged),
    (32, Error::NoActiveChallenge),
    (33, Error::ChallengeWindowStillOpen),
    (34, Error::InvalidEvidence),
    (35, Error::LeaseNotTransferable),
    (36, Error::InvalidConsumer),
    (37, Error::RateTooHigh),
    (38, Error::SchemaMigrationRequired),
    (39, Error::SchemaVersionUnsupported),
    (40, Error::NoPendingAdminTransfer),
    (41, Error::AdminTransferExpired),
    (42, Error::InvalidAdmin),
    (43, Error::InvalidEndpointHash),
    (44, Error::ContractPaused),
    (45, Error::InvalidTokenBehavior),
    (46, Error::FeeTooHigh),
    (47, Error::FeeRecipientNotSet),
    (48, Error::InvalidFeeRecipient),
    (49, Error::InvalidAttestorConfig),
    (50, Error::InsufficientAttestations),
    (51, Error::DuplicateAttestorSignature),
    (52, Error::UnknownAttestor),
    (53, Error::InvalidAttestorOrder),
    (54, Error::InvalidBatchSize),
    (55, Error::DuplicateLeaseId),
    (56, Error::DuplicateServiceId),
    (57, Error::ServiceLimitExceeded),
    (58, Error::InvalidAttestorKey),
    (59, Error::InvalidWasmHash),
    (60, Error::InvalidToken),
    (61, Error::InvalidTokenInterface),
    (62, Error::NoPendingLeaseTransfer),
    (63, Error::LeaseTransferExpired),
    (64, Error::ServiceRetired),
    (65, Error::EscrowCapExceeded),
    (66, Error::InvalidEscrowCap),
    (67, Error::EscrowTokenLocked),
    (68, Error::NoPendingProtocolFee),
    (69, Error::ProtocolFeeDelayNotElapsed),
    (70, Error::InvalidOpenLeaseLimit),
    (71, Error::OpenLeaseLimitExceeded),
    (72, Error::AttestationValidityTooLong),
];

#[test]
fn test_error_discriminants_are_pinned() {
    for (code, variant) in ERROR_ABI {
        // Variant -> number, as clients and `try_*` tests compare it.
        assert_eq!(variant as u32, code, "{variant:?} changed its code");
        assert_eq!(
            soroban_sdk::Error::from(variant),
            soroban_sdk::Error::from_contract_error(code),
        );
        // Number -> variant, as the host decodes it.
        assert_eq!(
            Error::try_from(soroban_sdk::Error::from_contract_error(code)),
            Ok(variant),
            "code {code} no longer decodes to {variant:?}"
        );
    }
}

#[test]
fn test_error_codes_are_contiguous_with_no_gap_or_insertion() {
    // Codes run 1..=N with no hole: the table above is indexed by code.
    for (index, (code, _)) in ERROR_ABI.iter().enumerate() {
        assert_eq!(*code, index as u32 + 1);
    }
    // Inserting a variant in the middle shifts every later discriminant, which
    // `test_error_discriminants_are_pinned` catches. Appending one without
    // recording it here is caught by the code past the tail now decoding.
    let next = ERROR_ABI.len() as u32 + 1;
    assert!(
        Error::try_from(soroban_sdk::Error::from_contract_error(next)).is_err(),
        "code {next} decodes: append the new variant to ERROR_ABI and the docs table"
    );
}

// ---------------------------------------------------------------------------
// Paged views
// ---------------------------------------------------------------------------

/// Persistent TTL of a service entry, read from outside the contract.
fn service_ttl(env: &Env, registry_id: &Address, service_id: u64) -> u32 {
    env.as_contract(registry_id, || {
        env.storage()
            .persistent()
            .get_ttl(&storage::DataKey::Service(service_id))
    })
}

/// Persistent TTL of a lease entry, read from outside the contract.
fn lease_ttl(env: &Env, registry_id: &Address, lease_id: u64) -> u32 {
    env.as_contract(registry_id, || {
        env.storage()
            .persistent()
            .get_ttl(&storage::DataKey::Lease(lease_id))
    })
}

/// Instance TTL, read from outside the contract.
fn instance_ttl(env: &Env, registry_id: &Address) -> u32 {
    env.as_contract(registry_id, || env.storage().instance().get_ttl())
}

#[test]
fn test_get_services_pages_to_the_end() {
    let env = Env::default();
    let ctx = setup(&env);
    for _ in 0..5 {
        register_default_service(&env, &ctx);
    }

    let first = ctx.registry.get_services(&1, &2);
    assert_eq!(first.services.len(), 2);
    assert_eq!(first.services.get(0).unwrap().service_id, 1);
    assert_eq!(first.services.get(1).unwrap().service_id, 2);
    assert_eq!(first.next_start, 3);
    assert!(!first.done);

    let second = ctx.registry.get_services(&first.next_start, &2);
    assert_eq!(second.services.len(), 2);
    assert_eq!(second.services.get(1).unwrap().service_id, 4);
    assert_eq!(second.next_start, 5);
    assert!(!second.done);

    let last = ctx.registry.get_services(&second.next_start, &2);
    assert_eq!(last.services.len(), 1);
    assert_eq!(last.services.get(0).unwrap().service_id, 5);
    assert!(last.done);
    assert_eq!(last.next_start, 6);
}

#[test]
fn test_get_services_bounds_the_page_size() {
    let env = Env::default();
    let ctx = setup(&env);
    register_default_service(&env, &ctx);

    assert_eq!(
        ctx.registry.try_get_services(&1, &0),
        Err(Ok(Error::InvalidLimit))
    );
    assert_eq!(
        ctx.registry.try_get_services(&1, &(MAX_PAGE_SIZE + 1)),
        Err(Ok(Error::InvalidLimit))
    );
    assert_eq!(
        ctx.registry.try_get_leases(&1, &0),
        Err(Ok(Error::InvalidLimit))
    );
    assert_eq!(
        ctx.registry.try_get_leases(&1, &(MAX_PAGE_SIZE + 1)),
        Err(Ok(Error::InvalidLimit))
    );

    // The largest legal page is served, not just accepted.
    let page = ctx.registry.get_services(&1, &MAX_PAGE_SIZE);
    assert_eq!(page.services.len(), 1);
    assert!(page.done);
}

#[test]
fn test_paging_past_the_end_is_empty_and_done() {
    let env = Env::default();
    let ctx = setup(&env);

    // Nothing registered yet: the id space is already exhausted.
    let empty = ctx.registry.get_services(&1, &10);
    assert_eq!(empty.services.len(), 0);
    assert!(empty.done);

    register_default_service(&env, &ctx);
    let past = ctx.registry.get_services(&2, &10);
    assert_eq!(past.services.len(), 0);
    assert!(past.done);
    assert_eq!(past.next_start, 2);

    let past_leases = ctx.registry.get_leases(&2, &10);
    assert_eq!(past_leases.leases.len(), 0);
    assert!(past_leases.done);
}

#[test]
fn test_get_services_skips_an_evicted_entry_and_keeps_going() {
    let env = Env::default();
    let ctx = setup(&env);
    for _ in 0..4 {
        register_default_service(&env, &ctx);
    }

    let registry_id = ctx.registry_id();
    env.as_contract(&registry_id, || {
        env.storage()
            .persistent()
            .remove(&storage::DataKey::Service(2));
    });

    let first = ctx.registry.get_services(&1, &2);
    assert_eq!(first.services.len(), 1);
    assert_eq!(first.services.get(0).unwrap().service_id, 1);
    assert_eq!(first.next_start, 3);
    assert!(!first.done, "a short page is not the end of the catalogue");

    let rest = ctx.registry.get_services(&first.next_start, &2);
    assert_eq!(rest.services.len(), 2);
    assert_eq!(rest.services.get(1).unwrap().service_id, 4);
    assert!(rest.done);

    // The page skipped the gap; the single lookup still reports it.
    assert_eq!(
        ctx.registry.try_get_service(&2),
        Err(Ok(Error::ServiceNotFound))
    );
    assert_eq!(ctx.registry.service_count(), 4);
}

#[test]
fn test_get_leases_skips_an_evicted_entry_and_keeps_going() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    for _ in 0..3 {
        ctx.registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    }

    let registry_id = ctx.registry_id();
    let horizon = storage::lease_ttl_extend(&env, &ctx.registry.get_lease(&1));
    env.as_contract(&registry_id, || {
        env.storage()
            .persistent()
            .remove(&storage::DataKey::Lease(2));
    });
    advance_until_bump_is_due(&env, horizon);
    let before = [
        lease_ttl(&env, &registry_id, 1),
        lease_ttl(&env, &registry_id, 3),
    ];

    let first = ctx.registry.get_leases(&1, &2);
    let first_effects = last_invocation(&env);
    assert_eq!(first.leases.len(), 1);
    assert_eq!(first.leases.get(0).unwrap().lease_id, 1);
    assert_eq!(first.next_start, 3);
    assert!(!first.done, "a short page is not the end of the catalogue");

    let rest = ctx.registry.get_leases(&first.next_start, &2);
    let rest_effects = last_invocation(&env);
    assert_eq!(rest.leases.len(), 1);
    assert_eq!(rest.leases.get(0).unwrap().lease_id, 3);
    assert_eq!(rest.next_start, 4);
    assert!(rest.done);

    for (bumps, writes, rent) in [first_effects, rest_effects] {
        assert_eq!(bumps, 0, "get_leases extended a storage TTL");
        assert_eq!(writes, 0, "get_leases wrote the ledger");
        assert_eq!(rent, 0, "get_leases charged the caller rent");
    }
    assert_eq!(lease_ttl(&env, &registry_id, 1), before[0]);
    assert_eq!(lease_ttl(&env, &registry_id, 3), before[1]);

    // The page skipped the gap; the single lookup still reports it.
    assert_eq!(
        ctx.registry.try_get_lease(&2),
        Err(Ok(Error::LeaseNotFound))
    );
    assert_eq!(ctx.registry.lease_count(), 3);
}

#[test]
fn test_get_leases_pages_across_services_in_id_order() {
    let env = Env::default();
    let ctx = setup(&env);
    let first_service = register_default_service(&env, &ctx);
    let second_service = register_default_service(&env, &ctx);

    ctx.registry
        .create_lease(&ctx.consumer, &first_service, &10, &3_600);
    ctx.registry
        .create_lease(&ctx.consumer, &second_service, &10, &3_600);
    ctx.registry
        .create_lease(&ctx.consumer, &first_service, &5, &3_600);

    let page = ctx.registry.get_leases(&1, &2);
    assert_eq!(page.leases.len(), 2);
    assert_eq!(page.leases.get(0).unwrap().lease_id, 1);
    assert_eq!(page.leases.get(1).unwrap().lease_id, 2);
    assert_eq!(page.next_start, 3);
    assert!(!page.done);

    let tail = ctx.registry.get_leases(&page.next_start, &2);
    assert_eq!(tail.leases.len(), 1);
    assert_eq!(tail.leases.get(0).unwrap().lease_id, 3);
    assert_eq!(tail.leases.get(0).unwrap().service_id, first_service);
    assert!(tail.done);
}

#[test]
fn test_paged_views_extend_no_ttl() {
    let env = Env::default();
    let ctx = setup(&env);
    for _ in 0..3 {
        register_default_service(&env, &ctx);
    }
    let registry_id = ctx.registry_id();

    let before = [
        service_ttl(&env, &registry_id, 1),
        service_ttl(&env, &registry_id, 2),
        service_ttl(&env, &registry_id, 3),
    ];
    let instance_before = instance_ttl(&env, &registry_id);

    let page = ctx.registry.get_services(&1, &MAX_PAGE_SIZE);
    assert_eq!(page.services.len(), 3);
    let lease_page = ctx.registry.get_leases(&1, &MAX_PAGE_SIZE);
    assert_eq!(lease_page.leases.len(), 0);

    for (index, id) in (1..=3u64).enumerate() {
        assert_eq!(
            service_ttl(&env, &registry_id, id),
            before[index],
            "reading a page must not charge rent on entry {id}"
        );
    }
    assert_eq!(instance_ttl(&env, &registry_id), instance_before);
}

#[test]
fn test_every_read_only_view_preserves_all_storage_ttls() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let pending_admin = Address::generate(&env);
    ctx.registry.propose_admin(&ctx.admin, &pending_admin);
    ctx.registry
        .propose_upgrade(&ctx.admin, &BytesN::from_array(&env, &[7; 32]));

    let pending_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry
        .settle_lease(&ctx.provider, &pending_lease, &10);

    let revoked_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let settled_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry
        .settle_lease(&ctx.provider, &settled_lease, &10);

    let cancel_lease = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100_000);
    ctx.registry
        .request_early_cancel(&ctx.consumer, &cancel_lease);

    env.ledger().set_timestamp(1_000 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&settled_lease);
    env.ledger().set_timestamp(1_100 + GRACE);
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &revoked_lease);
    ctx.registry.pause(&ctx.admin);

    let registry_id = ctx.registry_id();
    let persistent_keys = std::vec![
        DataKey::Service(service_id),
        DataKey::ServiceStats(service_id),
        DataKey::ProviderServices(ctx.provider.clone()),
        DataKey::Lease(pending_lease),
        DataKey::Lease(revoked_lease),
        DataKey::Lease(settled_lease),
        DataKey::Lease(cancel_lease),
        DataKey::LeaseRevoked(revoked_lease),
        DataKey::CancelRequest(cancel_lease),
        DataKey::Settlement(pending_lease),
        DataKey::Settlement(settled_lease),
    ];
    let views = [
        "get_admin",
        "get_pending_admin",
        "get_token",
        "get_protocol_fee",
        "get_pending_upgrade",
        "version",
        "service_count",
        "lease_count",
        "get_service",
        "services_for_provider",
        "get_lease",
        "quote_lease",
        "lease_status",
        "service_stats",
        "schema_version",
        "code_schema_version",
        "remaining_calls",
        "get_settlement",
        "is_paused",
        "locked_balance",
        "get_services",
        "get_leases",
    ];

    for view in views {
        let instance_before = instance_ttl(&env, &registry_id);
        let persistent_before: std::vec::Vec<u32> = persistent_keys
            .iter()
            .map(|key| persistent_ttl(&env, &registry_id, key))
            .collect();

        match view {
            "get_admin" => {
                ctx.registry.get_admin();
            }
            "get_pending_admin" => {
                ctx.registry.get_pending_admin();
            }
            "get_token" => {
                ctx.registry.get_token();
            }
            "get_protocol_fee" => {
                ctx.registry.get_protocol_fee();
            }
            "get_pending_upgrade" => {
                ctx.registry.get_pending_upgrade();
            }
            "version" => {
                ctx.registry.version();
            }
            "service_count" => {
                ctx.registry.service_count();
            }
            "lease_count" => {
                ctx.registry.lease_count();
            }
            "get_service" => {
                ctx.registry.get_service(&service_id);
            }
            "services_for_provider" => {
                ctx.registry.services_for_provider(&ctx.provider, &0, &10);
            }
            "get_lease" => {
                ctx.registry.get_lease(&pending_lease);
            }
            "quote_lease" => {
                ctx.registry.quote_lease(&service_id, &1, &60);
            }
            "lease_status" => {
                ctx.registry.lease_status(&revoked_lease);
            }
            "service_stats" => {
                ctx.registry.service_stats(&service_id);
            }
            "schema_version" => {
                ctx.registry.schema_version();
            }
            "code_schema_version" => {
                ctx.registry.code_schema_version();
            }
            "remaining_calls" => {
                ctx.registry.remaining_calls(&pending_lease);
            }
            "get_settlement" => {
                ctx.registry.get_settlement(&pending_lease);
            }
            "is_paused" => {
                ctx.registry.is_paused();
            }
            "locked_balance" => {
                ctx.registry.locked_balance(&pending_lease);
            }
            "get_services" => {
                ctx.registry.get_services(&1, &MAX_PAGE_SIZE);
            }
            "get_leases" => {
                ctx.registry.get_leases(&1, &MAX_PAGE_SIZE);
            }
            _ => panic!("unhandled read-only view: {view}"),
        }

        assert_eq!(
            instance_ttl(&env, &registry_id),
            instance_before,
            "{view} changed the instance TTL"
        );
        for (key, before) in persistent_keys.iter().zip(persistent_before) {
            assert_eq!(
                persistent_ttl(&env, &registry_id, key),
                before,
                "{view} changed TTL for {key:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Storage schema versioning
// ---------------------------------------------------------------------------

/// Overwrite the stored schema stamp, as an upgrade from a different schema
/// would leave it from the new code's point of view.
fn set_stored_schema(env: &Env, registry: &Address, version: Option<u32>) {
    env.as_contract(registry, || match version {
        Some(v) => storage::set_schema_version(env, v),
        None => env
            .storage()
            .instance()
            .remove(&storage::DataKey::SchemaVersion),
    });
}

/// Assert that every schema-gated, state-changing entry point returns `err`.
fn assert_state_changes_stopped(env: &Env, ctx: &Ctx, service_id: u64, lease_id: u64, err: Error) {
    let r = &ctx.registry;
    assert_eq!(
        r.try_set_token(&ctx.admin, &Address::generate(env)),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_propose_admin(&ctx.admin, &Address::generate(env)),
        Err(Ok(err))
    );
    assert_eq!(r.try_cancel_admin_transfer(&ctx.admin), Err(Ok(err)));
    assert_eq!(r.try_accept_admin(&Address::generate(env)), Err(Ok(err)));
    assert_eq!(
        r.try_register_service(&ctx.provider, &RATE, &endpoint_hash(env)),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_set_service_active(&ctx.provider, &service_id, &false),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_create_lease(&ctx.consumer, &service_id, &1, &60),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_settle_lease(&ctx.provider, &lease_id, &1),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_update_service(&ctx.provider, &service_id, &RATE, &endpoint_hash(env)),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_set_service_attestor(&ctx.provider, &service_id, &None),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_create_lease_for(&Address::generate(env), &ctx.consumer, &service_id, &1, &60),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_request_early_cancel(&ctx.consumer, &lease_id),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_withdraw_early_cancel(&ctx.consumer, &lease_id),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_reject_early_cancel(&ctx.provider, &lease_id),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_approve_early_cancel(&ctx.provider, &lease_id, &1),
        Err(Ok(err))
    );
    let attestation = UsageAttestation {
        lease_id,
        service_id,
        verified_calls: 1,
        valid_until: 0,
        signature: BytesN::from_array(env, &[0u8; 64]),
    };
    assert_eq!(
        r.try_settle_lease_attested(&ctx.provider, &lease_id, &1, &attestation),
        Err(Ok(err))
    );
    assert_eq!(
        r.try_set_service_attestors(&ctx.provider, &service_id, &None),
        Err(Ok(err))
    );
    let threshold_attestation = ThresholdUsageAttestation {
        lease_id,
        service_id,
        verified_calls: 1,
        valid_until: 0,
        signatures: Vec::new(env),
    };
    assert_eq!(
        r.try_settle_lease_threshold_attested(&ctx.provider, &lease_id, &1, &threshold_attestation),
        Err(Ok(err))
    );
}

/// The schema number is pinned as a literal, and the `storageSchemaVersion`
/// metadata in `lib.rs` (which `contractmeta!` cannot derive from the constant)
/// must move with it.
#[test]
fn test_schema_version_is_pinned_in_code_and_metadata() {
    assert_eq!(SCHEMA_VERSION, 1);
    let lib = include_str!("lib.rs");
    assert!(
        lib.contains(r#"contractmeta!(key = "storageSchemaVersion", val = "1");"#),
        "storageSchemaVersion metadata drifted from SCHEMA_VERSION"
    );
}

#[test]
fn test_init_stamps_the_schema_version() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(ctx.registry.schema_version(), SCHEMA_VERSION);
    assert_eq!(ctx.registry.code_schema_version(), SCHEMA_VERSION);
}

#[test]
fn test_schema_version_requires_init() {
    let env = Env::default();
    let registry = KeyLeaseRegistryClient::new(&env, &env.register(KeyLeaseRegistry, ()));

    assert_eq!(
        registry.try_schema_version(),
        Err(Ok(Error::NotInitialized))
    );
}

#[test]
fn test_init_rejects_a_preexisting_schema_stamp() {
    let env = Env::default();
    env.mock_all_auths();
    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&env, &registry_id);

    // State this contract did not write: a schema stamp but no admin.
    set_stored_schema(&env, &registry_id, Some(SCHEMA_VERSION + 1));
    assert_eq!(
        registry.try_init(&Address::generate(&env)),
        Err(Ok(Error::AlreadyInitialized))
    );
}

#[test]
fn test_newer_stored_schema_is_rejected_everywhere() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let escrow = ctx.token.balance(&ctx.registry_id());

    // As seen by an older Wasm after a downgrade.
    set_stored_schema(&env, &ctx.registry_id(), Some(SCHEMA_VERSION + 1));
    env.ledger().set_timestamp(3_600 + GRACE + 1);

    assert_state_changes_stopped(
        &env,
        &ctx,
        service_id,
        lease_id,
        Error::SchemaVersionUnsupported,
    );
    // A downgrade cannot be "migrated" into place either.
    assert_eq!(
        ctx.registry.try_migrate(&ctx.admin),
        Err(Ok(Error::SchemaVersionUnsupported))
    );
    assert_eq!(ctx.registry.schema_version(), SCHEMA_VERSION + 1);
    // No value moved while stopped.
    assert_eq!(ctx.token.balance(&ctx.registry_id()), escrow);
}

#[test]
fn test_older_stored_schema_stops_until_migrated() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // A registry deployed before versioning, after upgrading to this Wasm.
    set_stored_schema(&env, &ctx.registry_id(), None);
    assert_eq!(ctx.registry.schema_version(), LEGACY_SCHEMA_VERSION);
    env.ledger().set_timestamp(3_601);

    assert_state_changes_stopped(
        &env,
        &ctx,
        service_id,
        lease_id,
        Error::SchemaMigrationRequired,
    );

    assert_eq!(ctx.registry.migrate(&ctx.admin), SCHEMA_VERSION);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &SchemaMigrated {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            from_version: LEGACY_SCHEMA_VERSION,
            to_version: SCHEMA_VERSION,
        },
    );
    assert_eq!(ctx.registry.schema_version(), SCHEMA_VERSION);

    // Pre-existing data survived the migration and the registry runs again.
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    finalize_after_challenge_window(&env, &ctx, &lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), 10 * RATE);
    register_default_service(&env, &ctx);
}

#[test]
fn test_migrate_is_admin_only() {
    let env = Env::default();
    let ctx = setup(&env);
    set_stored_schema(&env, &ctx.registry_id(), None);

    assert_eq!(
        ctx.registry.try_migrate(&Address::generate(&env)),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.schema_version(), LEGACY_SCHEMA_VERSION);
}

#[test]
fn test_migrate_requires_init() {
    let env = Env::default();
    env.mock_all_auths();
    let registry = KeyLeaseRegistryClient::new(&env, &env.register(KeyLeaseRegistry, ()));

    assert_eq!(
        registry.try_migrate(&Address::generate(&env)),
        Err(Ok(Error::NotInitialized))
    );
}

#[test]
fn test_migrate_when_current_is_a_silent_no_op() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(ctx.registry.migrate(&ctx.admin), SCHEMA_VERSION);
    assert!(
        env.events()
            .all()
            .filter_by_contract(&ctx.registry_id())
            .events()
            .is_empty(),
        "a no-op migrate must not publish"
    );
    // Still authorized, even as a no-op.
    assert_eq!(
        ctx.registry.try_migrate(&Address::generate(&env)),
        Err(Ok(Error::Unauthorized))
    );
}

#[test]
fn test_migration_without_a_path_is_rejected() {
    let env = Env::default();
    // Every version below SCHEMA_VERSION has a step; anything else does not.
    assert_eq!(storage::migrate_step(&env, LEGACY_SCHEMA_VERSION), Ok(()));
    assert_eq!(
        storage::migrate_step(&env, SCHEMA_VERSION),
        Err(Error::SchemaVersionUnsupported)
    );
    assert_eq!(
        storage::migrate_step(&env, u32::MAX),
        Err(Error::SchemaVersionUnsupported)
    );
}

/// The upgrade entry points must stay reachable while the registry is
/// stopped, or a bad upgrade could never be rolled back. Their admin check
/// still applies.
#[test]
fn test_upgrade_is_not_blocked_by_a_schema_mismatch() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    set_stored_schema(&env, &ctx.registry_id(), Some(SCHEMA_VERSION + 1));
    let wasm = BytesN::from_array(&env, &[9u8; 32]);

    // An impostor gets the auth error, not the schema error...
    assert_eq!(
        ctx.registry
            .try_propose_upgrade(&Address::generate(&env), &wasm),
        Err(Ok(Error::Unauthorized))
    );
    // ...while the admin can propose, cancel and propose again...
    ctx.registry.propose_upgrade(&ctx.admin, &wasm);
    ctx.registry.cancel_upgrade(&ctx.admin);
    ctx.registry.propose_upgrade(&ctx.admin, &wasm);
    // ...and, once the delay has passed, get past every guard to the deployer,
    // which rejects this fabricated hash with a host error rather than a
    // contract error.
    env.ledger().set_timestamp(1_000 + UPGRADE_DELAY_SECS);
    assert!(matches!(
        ctx.registry.try_execute_upgrade(&ctx.admin),
        Err(Err(_))
    ));
}

#[test]
fn test_ttl_bumps_and_reads_work_while_stopped() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    set_stored_schema(&env, &ctx.registry_id(), None);

    ctx.registry.bump_service(&service_id);
    ctx.registry.bump_lease(&lease_id);
    assert_eq!(ctx.registry.get_lease(&lease_id).lease_id, lease_id);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 10 * RATE);
}

// ---------------------------------------------------------------------------
// Two-step admin rotation
// ---------------------------------------------------------------------------

/// Assert that the last invocation was authorized by exactly `who`.
fn assert_authorized_only_by(env: &Env, who: &Address) {
    let auths = env.auths();
    assert_eq!(auths.len(), 1, "expected one authorizer, got {auths:?}");
    assert_eq!(&auths[0].0, who);
}

#[test]
fn test_admin_transfer_happy_path() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);

    let expires_at = ctx.registry.propose_admin(&ctx.admin, &new_admin);
    assert_eq!(expires_at, 1_000 + ADMIN_TRANSFER_WINDOW_SECS);
    assert_authorized_only_by(&env, &ctx.admin);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &AdminTransferProposed {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            new_admin: new_admin.clone(),
            expires_at,
        },
    );

    // Proposing changes nothing yet.
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
    assert_eq!(
        ctx.registry.get_pending_admin(),
        Some(PendingAdminTransfer {
            proposed_by: ctx.admin.clone(),
            new_admin: new_admin.clone(),
            proposed_at: 1_000,
            expires_at,
        })
    );

    ctx.registry.accept_admin(&new_admin);
    assert_authorized_only_by(&env, &new_admin);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &AdminTransferAccepted {
            schema_version: EVENT_SCHEMA_VERSION,
            previous_admin: ctx.admin.clone(),
            new_admin: new_admin.clone(),
        },
    );
    assert_eq!(ctx.registry.get_admin(), new_admin);
    assert_eq!(ctx.registry.get_pending_admin(), None);
}

#[test]
fn test_admin_transfer_moves_every_admin_right() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);
    let other_token = env.register(MockToken, ());
    let wasm = BytesN::from_array(&env, &[9u8; 32]);

    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    ctx.registry.accept_admin(&new_admin);

    // The outgoing admin is locked out of every admin entry point...
    assert_eq!(
        ctx.registry.try_set_token(&ctx.admin, &other_token),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_propose_upgrade(&ctx.admin, &wasm),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_execute_upgrade(&ctx.admin),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_cancel_upgrade(&ctx.admin),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_propose_admin(&ctx.admin, &Address::generate(&env)),
        Err(Ok(Error::Unauthorized))
    );

    // ...and the incoming one holds them.
    ctx.registry.set_token(&new_admin, &other_token);
    assert_eq!(ctx.registry.get_token(), other_token);

    // It can rotate again, including back to the original admin.
    ctx.registry.propose_admin(&new_admin, &ctx.admin);
    ctx.registry.accept_admin(&ctx.admin);
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
}

#[test]
fn test_accepted_admin_holds_pause_and_protocol_fee_rights() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let escrow_before = ctx.token.balance(&ctx.registry_id());
    let provider_before = ctx.token.balance(&ctx.provider);
    let consumer_before = ctx.token.balance(&ctx.consumer);
    let new_admin = Address::generate(&env);
    let third_party = Address::generate(&env);
    let fee_recipient = Address::generate(&env);

    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    ctx.registry.accept_admin(&new_admin);
    assert_eq!(ctx.registry.get_admin(), new_admin);

    // The previous admin and a third party are locked out of every right that
    // changed hands with the transfer.
    for caller in [&ctx.admin, &third_party] {
        assert_eq!(ctx.registry.try_pause(caller), Err(Ok(Error::Unauthorized)));
        assert_eq!(
            ctx.registry.try_unpause(caller),
            Err(Ok(Error::Unauthorized))
        );
        assert_eq!(
            ctx.registry
                .try_set_protocol_fee(caller, &250, &Some(fee_recipient.clone())),
            Err(Ok(Error::Unauthorized))
        );
    }
    assert!(!ctx.registry.is_paused());
    assert_eq!(ctx.registry.get_protocol_fee(), (0, None));

    // The accepted admin can pause, unpause and configure the protocol fee.
    ctx.registry.pause(&new_admin);
    assert!(ctx.registry.is_paused());
    ctx.registry.unpause(&new_admin);
    assert!(!ctx.registry.is_paused());
    ctx.registry
        .set_protocol_fee(&new_admin, &250, &Some(fee_recipient.clone()));
    assert_eq!(
        ctx.registry.get_protocol_fee(),
        (250, Some(fee_recipient.clone()))
    );

    // The outgoing admin stays locked out after the new admin configures it.
    assert_eq!(
        ctx.registry.try_set_protocol_fee(&ctx.admin, &0, &None),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.get_protocol_fee(), (250, Some(fee_recipient)));

    // The admin transfer itself moved no escrow.
    assert_eq!(ctx.token.balance(&ctx.registry_id()), escrow_before);
    assert_eq!(ctx.token.balance(&ctx.provider), provider_before);
    assert_eq!(ctx.token.balance(&ctx.consumer), consumer_before);
    assert_eq!(ctx.registry.locked_balance(&lease_id), 10 * RATE);
}

#[test]
fn test_propose_admin_is_admin_only() {
    let env = Env::default();
    let ctx = setup(&env);
    let impostor = Address::generate(&env);

    assert_eq!(
        ctx.registry.try_propose_admin(&impostor, &impostor),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.get_pending_admin(), None);
}

#[test]
fn test_propose_admin_rejects_the_current_admin() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry.try_propose_admin(&ctx.admin, &ctx.admin),
        Err(Ok(Error::InvalidAdmin))
    );
}

#[test]
fn test_propose_admin_requires_init() {
    let env = Env::default();
    env.mock_all_auths();
    let registry = KeyLeaseRegistryClient::new(&env, &env.register(KeyLeaseRegistry, ()));
    let someone = Address::generate(&env);

    assert_eq!(
        registry.try_propose_admin(&someone, &Address::generate(&env)),
        Err(Ok(Error::NotInitialized))
    );
    assert_eq!(
        registry.try_accept_admin(&someone),
        Err(Ok(Error::NotInitialized))
    );
}

#[test]
fn test_third_party_cannot_accept_a_proposal() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);
    let attacker = Address::generate(&env);

    ctx.registry.propose_admin(&ctx.admin, &new_admin);

    // An attacker accepting for itself is not the proposed address...
    assert_eq!(
        ctx.registry.try_accept_admin(&attacker),
        Err(Ok(Error::Unauthorized))
    );
    // ...nor is the outgoing admin.
    assert_eq!(
        ctx.registry.try_accept_admin(&ctx.admin),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
    assert!(ctx.registry.get_pending_admin().is_some());
}

#[test]
fn test_accept_admin_without_proposal_is_rejected() {
    let env = Env::default();
    let ctx = setup(&env);
    let attacker = Address::generate(&env);

    assert_eq!(
        ctx.registry.try_accept_admin(&attacker),
        Err(Ok(Error::NoPendingAdminTransfer))
    );
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
}

/// With real (non-mocked) authorization, an attacker signing for itself cannot
/// accept on behalf of the proposed admin, nor propose on behalf of the admin.
#[test]
fn test_admin_transfer_requires_the_real_signatures() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);
    let attacker = Address::generate(&env);
    let registry_id = ctx.registry_id();

    // Attacker signs a proposal that names the admin as the caller.
    env.mock_auths(&[MockAuth {
        address: &attacker,
        invoke: &MockAuthInvoke {
            contract: &registry_id,
            fn_name: "propose_admin",
            args: (&ctx.admin, &attacker).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(ctx
        .registry
        .try_propose_admin(&ctx.admin, &attacker)
        .is_err());
    env.mock_all_auths();
    assert_eq!(ctx.registry.get_pending_admin(), None);

    // A genuine proposal to `new_admin`...
    ctx.registry.propose_admin(&ctx.admin, &new_admin);

    // ...cannot be accepted with only the attacker's signature.
    env.mock_auths(&[MockAuth {
        address: &attacker,
        invoke: &MockAuthInvoke {
            contract: &registry_id,
            fn_name: "accept_admin",
            args: (&new_admin,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(ctx.registry.try_accept_admin(&new_admin).is_err());

    // ...nor with only the outgoing admin's signature.
    env.mock_auths(&[MockAuth {
        address: &ctx.admin,
        invoke: &MockAuthInvoke {
            contract: &registry_id,
            fn_name: "accept_admin",
            args: (&new_admin,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(ctx.registry.try_accept_admin(&new_admin).is_err());
    env.mock_all_auths();
    assert_eq!(ctx.registry.get_admin(), ctx.admin);

    // Control: the proposed admin's own signature succeeds.
    env.mock_auths(&[MockAuth {
        address: &new_admin,
        invoke: &MockAuthInvoke {
            contract: &registry_id,
            fn_name: "accept_admin",
            args: (&new_admin,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    ctx.registry.accept_admin(&new_admin);
    assert_eq!(ctx.registry.get_admin(), new_admin);
}

#[test]
fn test_admin_can_cancel_a_pending_transfer() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);

    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    ctx.registry.cancel_admin_transfer(&ctx.admin);
    assert_authorized_only_by(&env, &ctx.admin);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &AdminTransferCanceled {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            new_admin: new_admin.clone(),
        },
    );
    assert_eq!(ctx.registry.get_pending_admin(), None);

    // A cancelled proposal can no longer be accepted.
    assert_eq!(
        ctx.registry.try_accept_admin(&new_admin),
        Err(Ok(Error::NoPendingAdminTransfer))
    );
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
}

#[test]
fn test_cancel_admin_transfer_is_admin_only() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);

    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    // Neither a third party nor the proposed admin can cancel.
    assert_eq!(
        ctx.registry
            .try_cancel_admin_transfer(&Address::generate(&env)),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_cancel_admin_transfer(&new_admin),
        Err(Ok(Error::Unauthorized))
    );
    assert!(ctx.registry.get_pending_admin().is_some());
}

#[test]
fn test_cancel_without_proposal_is_rejected() {
    let env = Env::default();
    let ctx = setup(&env);

    assert_eq!(
        ctx.registry.try_cancel_admin_transfer(&ctx.admin),
        Err(Ok(Error::NoPendingAdminTransfer))
    );
}

#[test]
fn test_expired_proposal_cannot_be_accepted() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);

    let expires_at = ctx.registry.propose_admin(&ctx.admin, &new_admin);

    // Last acceptable second is `expires_at - 1`; at `expires_at` it is stale.
    env.ledger().set_timestamp(expires_at);
    assert_eq!(
        ctx.registry.try_accept_admin(&new_admin),
        Err(Ok(Error::AdminTransferExpired))
    );
    assert_eq!(ctx.registry.get_admin(), ctx.admin);

    // The stale proposal stays visible and can be cleared by the admin.
    assert!(ctx.registry.get_pending_admin().is_some());
    ctx.registry.cancel_admin_transfer(&ctx.admin);
    assert_eq!(ctx.registry.get_pending_admin(), None);
}

#[test]
fn test_proposal_is_acceptable_until_just_before_expiry() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);

    let expires_at = ctx.registry.propose_admin(&ctx.admin, &new_admin);
    env.ledger().set_timestamp(expires_at - 1);
    ctx.registry.accept_admin(&new_admin);
    assert_eq!(ctx.registry.get_admin(), new_admin);
}

#[test]
fn test_new_proposal_replaces_the_previous_one() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let first = Address::generate(&env);
    let second = Address::generate(&env);

    ctx.registry.propose_admin(&ctx.admin, &first);
    env.ledger().set_timestamp(2_000);
    let expires_at = ctx.registry.propose_admin(&ctx.admin, &second);
    assert_eq!(expires_at, 2_000 + ADMIN_TRANSFER_WINDOW_SECS);

    // The superseded successor can no longer take over.
    assert_eq!(
        ctx.registry.try_accept_admin(&first),
        Err(Ok(Error::Unauthorized))
    );
    ctx.registry.accept_admin(&second);
    assert_eq!(ctx.registry.get_admin(), second);
}

#[test]
fn test_accepted_proposal_cannot_be_replayed() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);

    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    ctx.registry.accept_admin(&new_admin);
    // Hand back to the original admin; the old proposal must not resurrect.
    ctx.registry.propose_admin(&new_admin, &ctx.admin);
    ctx.registry.accept_admin(&ctx.admin);

    assert_eq!(
        ctx.registry.try_accept_admin(&new_admin),
        Err(Ok(Error::NoPendingAdminTransfer))
    );
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
}

#[test]
fn test_proposal_from_a_previous_admin_is_ignored() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);
    let attacker = Address::generate(&env);

    // A proposal that names an admin no longer in office (as could survive an
    // upgrade that rewrote `Admin`) must not be acceptable.
    env.as_contract(&ctx.registry_id(), || {
        storage::set_pending_admin(
            &env,
            &PendingAdminTransfer {
                proposed_by: attacker.clone(),
                new_admin: new_admin.clone(),
                proposed_at: 0,
                expires_at: u64::MAX,
            },
        );
    });
    assert_eq!(
        ctx.registry.try_accept_admin(&new_admin),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
}

#[test]
fn test_admin_transfer_does_not_touch_escrow() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let escrow = ctx.token.balance(&ctx.registry_id());
    let new_admin = Address::generate(&env);

    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    ctx.registry.accept_admin(&new_admin);

    assert_eq!(ctx.token.balance(&ctx.registry_id()), escrow);
    env.ledger().set_timestamp(3_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    finalize_after_challenge_window(&env, &ctx, &lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), 10 * RATE);
}

#[test]
fn test_admin_transfer_extends_instance_ttl() {
    let env = Env::default();
    let ctx = setup(&env);
    let new_admin = Address::generate(&env);

    env.ledger()
        .with_mut(|l| l.sequence_number += LEDGER_BUMP_EXTEND - 10);
    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    let ttl = env.as_contract(&ctx.registry_id(), || env.storage().instance().get_ttl());
    assert_eq!(ttl, LEDGER_BUMP_EXTEND);

    env.ledger()
        .with_mut(|l| l.sequence_number += LEDGER_BUMP_EXTEND - 10);
    ctx.registry.accept_admin(&new_admin);
    let ttl = env.as_contract(&ctx.registry_id(), || env.storage().instance().get_ttl());
    assert_eq!(ttl, LEDGER_BUMP_EXTEND);
}

// ---------------------------------------------------------------------------
// Admin emergency pause (#120)
// ---------------------------------------------------------------------------

#[test]
fn test_pause_flag_defaults_to_unpaused() {
    let env = Env::default();
    let ctx = setup(&env);

    // No `DataKey::Paused` was written by `init`, so an upgraded registry that
    // predates the flag starts accepting new commitments without a migration.
    assert!(!ctx.registry.is_paused());
}

#[test]
fn test_pause_and_unpause_transitions_and_events() {
    let env = Env::default();
    let ctx = setup(&env);

    assert!(!ctx.registry.is_paused());

    ctx.registry.pause(&ctx.admin);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &EmergencyPaused {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
        },
    );
    assert!(ctx.registry.is_paused());

    ctx.registry.unpause(&ctx.admin);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &EmergencyUnpaused {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
        },
    );
    assert!(!ctx.registry.is_paused());
}

#[test]
fn test_pause_and_unpause_are_admin_only() {
    let env = Env::default();
    let ctx = setup(&env);
    let impostor = Address::generate(&env);

    assert_eq!(
        ctx.registry.try_pause(&impostor),
        Err(Ok(Error::Unauthorized))
    );
    assert!(!ctx.registry.is_paused());

    ctx.registry.pause(&ctx.admin);

    assert_eq!(
        ctx.registry.try_unpause(&impostor),
        Err(Ok(Error::Unauthorized))
    );
    assert!(ctx.registry.is_paused());
}

#[test]
fn test_paused_contract_blocks_new_commitments_only() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let delegate = Address::generate(&env);
    let other_endpoint = BytesN::from_array(&env, &[1u8; 32]);

    ctx.registry.pause(&ctx.admin);
    assert!(ctx.registry.is_paused());

    assert_eq!(
        ctx.registry
            .try_register_service(&ctx.provider, &RATE, &other_endpoint),
        Err(Ok(Error::ContractPaused))
    );
    assert_eq!(
        ctx.registry
            .try_set_service_active(&ctx.provider, &service_id, &false),
        Err(Ok(Error::ContractPaused))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &10, &3_600),
        Err(Ok(Error::ContractPaused))
    );
    // The delegated path shares the mint helper; it must not be a bypass.
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &10, &3_600,),
        Err(Ok(Error::ContractPaused))
    );

    ctx.registry.unpause(&ctx.admin);

    let new_service_id = ctx
        .registry
        .register_service(&ctx.provider, &RATE, &other_endpoint);
    assert_eq!(new_service_id, 2);
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &false);
    assert!(!ctx.registry.get_service(&service_id).is_active);
    ctx.registry
        .set_service_active(&ctx.provider, &service_id, &true);
    assert_eq!(
        ctx.registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600),
        1
    );
}

#[test]
fn test_paused_contract_still_releases_settlement_and_revocation_refunds() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_to_settle = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let lease_to_revoke = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let consumer_before = ctx.token.balance(&ctx.consumer);

    ctx.registry.pause(&ctx.admin);
    assert!(ctx.registry.is_paused());

    // Provider payout must not be hostage to the pause.
    env.ledger().set_timestamp(1_000 + 3_600);
    ctx.registry
        .settle_lease(&ctx.provider, &lease_to_settle, &4);
    finalize_after_challenge_window(&env, &ctx, &lease_to_settle);
    assert!(ctx.registry.get_lease(&lease_to_settle).settled);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(ctx.token.balance(&ctx.consumer), consumer_before + RATE * 6);

    // Nor must the consumer's full refund for an unserved lease.
    env.ledger().set_timestamp(1_000 + 3_600 + GRACE + 1);
    ctx.registry
        .revoke_expired_lease(&ctx.consumer, &lease_to_revoke);
    assert!(ctx.registry.get_lease(&lease_to_revoke).settled);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        consumer_before + RATE * 6 + RATE * 10
    );
}

#[test]
fn test_paused_read_views_preserve_ttl_and_explicit_bumps_remain_available() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let new_admin = Address::generate(&env);
    ctx.registry.propose_admin(&ctx.admin, &new_admin);
    ctx.registry
        .propose_upgrade(&ctx.admin, &BytesN::from_array(&env, &[7; 32]));
    let pending = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.settle_lease(&ctx.provider, &pending, &10);
    let paid = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    env.ledger().set_timestamp(1_100);
    ctx.registry.settle_lease(&ctx.provider, &paid, &1);
    env.ledger().set_timestamp(1_100 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&paid);
    let revoked = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100);
    let cancel = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &100_000);
    ctx.registry.request_early_cancel(&ctx.consumer, &cancel);
    env.ledger()
        .set_timestamp(1_100 + CHALLENGE_WINDOW_SECS + 100 + GRACE + 1);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &revoked);
    ctx.registry.pause(&ctx.admin);

    assert!(ctx.registry.is_paused());
    assert_eq!(ctx.registry.get_admin(), ctx.admin);
    assert_eq!(
        ctx.registry.get_pending_admin().unwrap().new_admin,
        new_admin
    );
    assert_eq!(ctx.registry.get_token(), ctx.token.address);
    assert_eq!(ctx.registry.get_protocol_fee(), (0, None));
    assert!(ctx.registry.get_pending_upgrade().is_some());
    assert_eq!(ctx.registry.service_count(), 1);
    assert_eq!(ctx.registry.lease_count(), 4);
    assert_eq!(ctx.registry.get_service(&service_id).provider, ctx.provider);
    assert_eq!(
        ctx.registry
            .services_for_provider(&ctx.provider, &0, &10)
            .service_ids
            .len(),
        1
    );
    assert_eq!(ctx.registry.get_lease(&pending).consumer, ctx.consumer);
    assert_eq!(
        ctx.registry
            .quote_lease(&service_id, &1, &60)
            .locked_deposit,
        RATE
    );
    assert_eq!(ctx.registry.lease_status(&revoked), LeaseStatus::Revoked);
    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 1,
            total_payout: RATE,
        }
    );
    assert_eq!(ctx.registry.schema_version(), SCHEMA_VERSION);
    assert_eq!(ctx.registry.code_schema_version(), SCHEMA_VERSION);
    assert_eq!(ctx.registry.remaining_calls(&pending), 0);
    assert_eq!(
        ctx.registry.get_settlement(&pending).state,
        SettlementState::Pending
    );
    assert_eq!(ctx.registry.locked_balance(&pending), RATE * 10);
    assert_eq!(
        ctx.registry.get_services(&1, &MAX_PAGE_SIZE).services.len(),
        1
    );
    assert_eq!(ctx.registry.get_leases(&1, &MAX_PAGE_SIZE).leases.len(), 4);
    assert!(!ctx.registry.version().is_empty());

    let registry_id = ctx.registry_id();
    let keys = [
        DataKey::Service(service_id),
        DataKey::ServiceStats(service_id),
        DataKey::ProviderServices(ctx.provider.clone()),
        DataKey::Lease(pending),
        DataKey::Lease(paid),
        DataKey::Lease(revoked),
        DataKey::Lease(cancel),
        DataKey::LeaseRevoked(revoked),
        DataKey::CancelRequest(cancel),
        DataKey::Settlement(pending),
        DataKey::Settlement(paid),
    ];
    let instance_before = instance_ttl(&env, &registry_id);
    let persistent_before: std::vec::Vec<_> = keys
        .iter()
        .map(|key| persistent_ttl(&env, &registry_id, key))
        .collect();
    // Repeat the read surface as a single paused read-only batch, then prove
    // none of the instance or persistent entries was extended.
    ctx.registry.get_admin();
    ctx.registry.get_pending_admin();
    ctx.registry.get_token();
    ctx.registry.get_protocol_fee();
    ctx.registry.get_pending_upgrade();
    ctx.registry.version();
    ctx.registry.service_count();
    ctx.registry.lease_count();
    ctx.registry.get_service(&service_id);
    ctx.registry.services_for_provider(&ctx.provider, &0, &10);
    ctx.registry.get_lease(&pending);
    ctx.registry.quote_lease(&service_id, &1, &60);
    ctx.registry.lease_status(&revoked);
    ctx.registry.service_stats(&service_id);
    ctx.registry.schema_version();
    ctx.registry.code_schema_version();
    ctx.registry.remaining_calls(&pending);
    ctx.registry.get_settlement(&pending);
    ctx.registry.is_paused();
    ctx.registry.locked_balance(&pending);
    ctx.registry.get_services(&1, &MAX_PAGE_SIZE);
    ctx.registry.get_leases(&1, &MAX_PAGE_SIZE);
    assert_eq!(instance_ttl(&env, &registry_id), instance_before);
    for (key, before) in keys.iter().zip(persistent_before) {
        assert_eq!(persistent_ttl(&env, &registry_id, key), before, "{key:?}");
    }

    // Explicit rent maintenance is intentionally callable during an incident;
    // its ordinary lease-state checks still apply.
    ctx.registry.bump_service(&service_id);
    ctx.registry.bump_lease(&cancel);
    assert!(ctx.registry.is_paused());
}

#[test]
fn test_paused_contract_blocks_service_updates_attestors_and_transfers() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let target = Address::generate(&env);

    ctx.registry.pause(&ctx.admin);

    assert_eq!(
        ctx.registry.try_update_service(
            &ctx.provider,
            &service_id,
            &RATE,
            &BytesN::from_array(&env, &[2u8; 32]),
        ),
        Err(Ok(Error::ContractPaused))
    );
    assert_eq!(
        ctx.registry.try_set_service_attestor(
            &ctx.provider,
            &service_id,
            &Some(BytesN::from_array(&env, &[3u8; 32]))
        ),
        Err(Ok(Error::ContractPaused))
    );
    assert_eq!(
        ctx.registry
            .try_transfer_lease(&ctx.consumer, &lease_id, &target),
        Err(Ok(Error::ContractPaused))
    );
    assert_eq!(
        ctx.registry
            .try_propose_lease_transfer(&ctx.consumer, &lease_id, &target),
        Err(Ok(Error::ContractPaused))
    );
}

#[test]
fn test_get_service_attestor_view_set_clear_unknown_and_ttl() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let key = BytesN::from_array(&env, &[7u8; 32]);

    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &Some(key.clone()));
    assert_eq!(ctx.registry.get_service_attestor(&service_id), Some(key));

    let registry_id = ctx.registry_id();
    let before = persistent_ttl(&env, &registry_id, &DataKey::ServiceAttestor(service_id));
    ctx.registry.get_service_attestor(&service_id);
    assert_eq!(
        persistent_ttl(&env, &registry_id, &DataKey::ServiceAttestor(service_id)),
        before
    );
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &None);
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
    assert_eq!(
        ctx.registry.try_get_service_attestor(&404),
        Err(Ok(Error::ServiceNotFound))
    );
}

#[test]
fn test_set_token_rejects_active_and_pending_settlement_but_allows_revoked() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let second_token_id = env.register(MockToken, ());
    MockTokenClient::new(&env, &second_token_id).init(&ctx.admin);

    let service_id = register_default_service(&env, &ctx);
    let active = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    assert_eq!(
        ctx.registry.try_set_token(&ctx.admin, &second_token_id),
        Err(Ok(Error::EscrowTokenLocked))
    );

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &active, &10);
    assert_eq!(
        ctx.registry.try_set_token(&ctx.admin, &second_token_id),
        Err(Ok(Error::EscrowTokenLocked))
    );

    env.ledger().set_timestamp(4_601 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&active);

    ctx.registry.set_token(&ctx.admin, &second_token_id);
    assert_eq!(ctx.registry.get_token(), second_token_id);
}

#[test]
fn test_protocol_fee_proposal_cancel_execute_and_events() {
    let env = Env::default();
    env.ledger().set_timestamp(10_000);
    let ctx = setup(&env);
    let recipient = Address::generate(&env);

    ctx.registry
        .propose_protocol_fee(&ctx.admin, &250, &Some(recipient.clone()));
    assert!(!env.events().all().events().is_empty());
    let pending = ctx.registry.get_pending_protocol_fee().unwrap();
    assert_eq!(pending.fee_bps, 250);
    assert_eq!(pending.fee_recipient, Some(recipient.clone()));
    assert_eq!(pending.execute_after, 10_000 + FEE_CHANGE_DELAY_SECS);
    assert_eq!(ctx.registry.get_protocol_fee(), (0, None));

    assert_eq!(
        ctx.registry.try_execute_protocol_fee(&ctx.admin),
        Err(Ok(Error::ProtocolFeeDelayNotElapsed))
    );

    env.ledger().set_timestamp(10_000 + FEE_CHANGE_DELAY_SECS);
    ctx.registry.execute_protocol_fee(&ctx.admin);
    assert_eq!(
        ctx.registry.get_protocol_fee(),
        (250, Some(recipient.clone()))
    );
    let cancelled_recipient = Address::generate(&env);
    ctx.registry
        .propose_protocol_fee(&ctx.admin, &500, &Some(cancelled_recipient.clone()));
    ctx.registry.cancel_protocol_fee(&ctx.admin);
    assert!(ctx.registry.get_pending_protocol_fee().is_none());
    assert_eq!(ctx.registry.get_protocol_fee().0, 250);
}

#[test]
fn test_fee_change_proposed_before_lease_applies_only_after_execution() {
    let env = Env::default();
    env.ledger().set_timestamp(20_000);
    let ctx = setup(&env);
    let recipient = Address::generate(&env);
    let service_id = register_default_service(&env, &ctx);

    ctx.registry
        .propose_protocol_fee(&ctx.admin, &250, &Some(recipient));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    assert_eq!(ctx.registry.get_protocol_fee(), (0, None));

    env.ledger().set_timestamp(20_000 + FEE_CHANGE_DELAY_SECS);
    ctx.registry.execute_protocol_fee(&ctx.admin);
    assert_eq!(ctx.registry.get_protocol_fee().0, 250);

    env.ledger().set_timestamp(20_000 + 3_600);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
}

// ---------------------------------------------------------------------------
// Property / model test: service_stats == sum of finalized settlements (#318)
// ---------------------------------------------------------------------------

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next() as usize) % upper
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ModelLeaseState {
    Active,
    Pending {
        verified_calls: u32,
        payout: i128,
        challengeable_until: u64,
    },
    Challenged {
        verified_calls: u32,
        payout: i128,
        challengeable_until: u64,
    },
    Finalized,
    Revoked,
}

#[derive(Clone, Debug)]
struct ModelLease {
    id: u64,
    service_idx: usize,
    allocated_calls: u32,
    rate_per_call: i128,
    expires_at: u64,
    state: ModelLeaseState,
}

fn assert_service_stats_match_model(
    ctx: &Ctx<'_>,
    service_ids: &[u64],
    expected: &[ServiceStats],
    context: &str,
) {
    for (idx, (&service_id, model)) in service_ids.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            ctx.registry.service_stats(&service_id),
            *model,
            "service_stats diverged for service[{idx}] (id={service_id}) after {context}"
        );
    }
}

fn run_service_stats_model(seed: u64, steps: usize) {
    let env = Env::default();
    let mut now: u64 = 1_000;
    env.ledger().set_timestamp(now);

    let ctx = setup(&env);
    // Give the consumer plenty of balance for many leases across services.
    ctx.token.mint(&ctx.consumer, &(FUNDING * 100));

    let rates = [RATE, RATE * 3, RATE * 7];
    let mut service_ids = std::vec::Vec::new();
    let mut expected = std::vec::Vec::new();
    for (i, &rate) in rates.iter().enumerate() {
        let mut hash_bytes = [0u8; 32];
        hash_bytes[0] = (i as u8) + 1;
        let sid = ctx.registry.register_service(
            &ctx.provider,
            &rate,
            &BytesN::from_array(&env, &hash_bytes),
        );
        service_ids.push(sid);
        expected.push(ServiceStats {
            settled_leases: 0,
            settled_calls: 0,
            total_payout: 0,
        });
    }

    let mut rng = XorShift64(seed);
    let mut leases: std::vec::Vec<ModelLease> = std::vec::Vec::new();

    assert_service_stats_match_model(&ctx, &service_ids, &expected, "initial setup");

    for step in 0..steps {
        let op = if leases.is_empty() { 0 } else { rng.range(8) };

        match op {
            // 0: create_lease
            0 => {
                let s_idx = rng.range(service_ids.len());
                let calls = (rng.range(15) as u32) + 1;
                let duration = ((rng.range(10) as u64) + 1) * 300;
                let lease_id = ctx.registry.create_lease(
                    &ctx.consumer,
                    &service_ids[s_idx],
                    &calls,
                    &duration,
                );
                leases.push(ModelLease {
                    id: lease_id,
                    service_idx: s_idx,
                    allocated_calls: calls,
                    rate_per_call: rates[s_idx],
                    expires_at: now + duration,
                    state: ModelLeaseState::Active,
                });
            }
            // 1: settle_lease (pending settlement — must NOT change service_stats)
            1 => {
                if let Some(lease) = leases
                    .iter_mut()
                    .find(|l| l.state == ModelLeaseState::Active)
                {
                    let verified = rng.range((lease.allocated_calls as usize) + 1) as u32;
                    if verified < lease.allocated_calls && now < lease.expires_at {
                        now = lease.expires_at;
                        env.ledger().set_timestamp(now);
                    }
                    ctx.registry
                        .settle_lease(&ctx.provider, &lease.id, &verified);
                    let payout = lease.rate_per_call * i128::from(verified);
                    lease.state = ModelLeaseState::Pending {
                        verified_calls: verified,
                        payout,
                        challengeable_until: now + CHALLENGE_WINDOW_SECS,
                    };
                }
            }
            // 2: challenge_settlement (must NOT change service_stats)
            2 => {
                if let Some(lease) = leases.iter_mut().find(|l| {
                    matches!(
                        l.state,
                        ModelLeaseState::Pending {
                            challengeable_until,
                            ..
                        } if now < challengeable_until
                    )
                }) {
                    ctx.registry.challenge_settlement(
                        &ctx.consumer,
                        &lease.id,
                        &evidence_hash(&env),
                    );
                    if let ModelLeaseState::Pending {
                        verified_calls,
                        payout,
                        challengeable_until,
                    } = lease.state
                    {
                        lease.state = ModelLeaseState::Challenged {
                            verified_calls,
                            payout,
                            challengeable_until,
                        };
                    }
                }
            }
            // 3: cancel_challenge (must NOT change service_stats)
            3 => {
                if let Some(lease) = leases
                    .iter_mut()
                    .find(|l| matches!(l.state, ModelLeaseState::Challenged { .. }))
                {
                    ctx.registry.cancel_challenge(&ctx.consumer, &lease.id);
                    if let ModelLeaseState::Challenged {
                        verified_calls,
                        payout,
                        challengeable_until,
                    } = lease.state
                    {
                        lease.state = ModelLeaseState::Pending {
                            verified_calls,
                            payout,
                            challengeable_until,
                        };
                    }
                }
            }
            // 4: resolve_challenge (uphold or reject)
            4 => {
                if let Some(lease) = leases
                    .iter_mut()
                    .find(|l| matches!(l.state, ModelLeaseState::Challenged { .. }))
                {
                    let upheld = rng.range(2) == 0;
                    ctx.registry
                        .resolve_challenge(&ctx.admin, &lease.id, &upheld);
                    if let ModelLeaseState::Challenged {
                        verified_calls,
                        payout,
                        ..
                    } = lease.state
                    {
                        let stats = &mut expected[lease.service_idx];
                        stats.settled_leases += 1;
                        if !upheld && payout > 0 {
                            stats.settled_calls += u64::from(verified_calls);
                            stats.total_payout += payout;
                        }
                        lease.state = ModelLeaseState::Finalized;
                    }
                }
            }
            // 5: finalize_settlement
            5 => {
                if let Some(lease) = leases
                    .iter_mut()
                    .find(|l| matches!(l.state, ModelLeaseState::Pending { .. }))
                {
                    if let ModelLeaseState::Pending {
                        verified_calls,
                        payout,
                        challengeable_until,
                    } = lease.state
                    {
                        if now < challengeable_until {
                            now = challengeable_until;
                            env.ledger().set_timestamp(now);
                        }
                        ctx.registry.finalize_settlement(&lease.id);
                        let stats = &mut expected[lease.service_idx];
                        stats.settled_leases += 1;
                        if payout > 0 {
                            stats.settled_calls += u64::from(verified_calls);
                            stats.total_payout += payout;
                        }
                        lease.state = ModelLeaseState::Finalized;
                    }
                }
            }
            // 6: early cancellation (request + approve)
            6 => {
                if let Some(lease) = leases
                    .iter_mut()
                    .find(|l| l.state == ModelLeaseState::Active && now < l.expires_at)
                {
                    let verified = rng.range((lease.allocated_calls as usize) + 1) as u32;
                    ctx.registry.request_early_cancel(&ctx.consumer, &lease.id);
                    ctx.registry
                        .approve_early_cancel(&ctx.provider, &lease.id, &verified);
                    let payout = lease.rate_per_call * i128::from(verified);
                    let stats = &mut expected[lease.service_idx];
                    stats.settled_leases += 1;
                    if payout > 0 {
                        stats.settled_calls += u64::from(verified);
                        stats.total_payout += payout;
                    }
                    lease.state = ModelLeaseState::Finalized;
                }
            }
            // 7: revoke_expired_lease (must NOT change service_stats)
            _ => {
                if let Some(lease) = leases
                    .iter_mut()
                    .find(|l| l.state == ModelLeaseState::Active)
                {
                    let revoke_at = lease.expires_at + GRACE + 1;
                    if now < revoke_at {
                        now = revoke_at;
                        env.ledger().set_timestamp(now);
                    }
                    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease.id);
                    lease.state = ModelLeaseState::Revoked;
                }
            }
        }

        assert_service_stats_match_model(
            &ctx,
            &service_ids,
            &expected,
            &std::format!("seed={seed} step={step} op={op}"),
        );
    }
}

#[test]
fn test_service_stats_property_model_matches_finalized_settlements() {
    for seed in [
        0x1234_5678_9abc_def0,
        0xfeed_face_cafe_babe,
        0xdead_beef_0000_0318,
        0x0000_0001_0000_0002,
        0xa5a5_5a5a_f0f0_0f0f,
    ] {
        run_service_stats_model(seed, 60);
    }
}

#[test]
fn test_service_stats_model_regression_mixed_lifecycle() {
    // Deterministic regression covering every transition across two services,
    // explicitly verifying that revocations and pending/challenged settlements
    // are excluded until finalized.
    let env = Env::default();
    let mut now = 1_000;
    env.ledger().set_timestamp(now);
    let ctx = setup(&env);

    let s1 = ctx
        .registry
        .register_service(&ctx.provider, &RATE, &endpoint_hash(&env));
    let mut hash2 = [0u8; 32];
    hash2[0] = 2;
    let s2 = ctx.registry.register_service(
        &ctx.provider,
        &(RATE * 5),
        &BytesN::from_array(&env, &hash2),
    );

    // 1. Pending settlement on s1: excluded from service_stats.
    let l_pending = ctx.registry.create_lease(&ctx.consumer, &s1, &10, &1_000);
    now += 1_000;
    env.ledger().set_timestamp(now);
    ctx.registry.settle_lease(&ctx.provider, &l_pending, &7);
    assert_eq!(
        ctx.registry.service_stats(&s1),
        ServiceStats {
            settled_leases: 0,
            settled_calls: 0,
            total_payout: 0,
        }
    );

    // 2. Challenge -> cancel -> finalize on s1: counted only on finalize.
    ctx.registry
        .challenge_settlement(&ctx.consumer, &l_pending, &evidence_hash(&env));
    ctx.registry.cancel_challenge(&ctx.consumer, &l_pending);
    assert_eq!(ctx.registry.service_stats(&s1).settled_leases, 0);
    now += CHALLENGE_WINDOW_SECS;
    env.ledger().set_timestamp(now);
    ctx.registry.finalize_settlement(&l_pending);
    assert_eq!(
        ctx.registry.service_stats(&s1),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 7,
            total_payout: RATE * 7,
        }
    );

    // 3. Challenge upheld on s1: settled_leases increments, calls and payout stay unchanged.
    let l_upheld = ctx.registry.create_lease(&ctx.consumer, &s1, &5, &500);
    now += 500;
    env.ledger().set_timestamp(now);
    ctx.registry.settle_lease(&ctx.provider, &l_upheld, &5);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &l_upheld, &evidence_hash(&env));
    ctx.registry.resolve_challenge(&ctx.admin, &l_upheld, &true);
    assert_eq!(
        ctx.registry.service_stats(&s1),
        ServiceStats {
            settled_leases: 2,
            settled_calls: 7,
            total_payout: RATE * 7,
        }
    );

    // 4. Challenge rejected on s2: counted with full verified calls and payout.
    let l_rejected = ctx.registry.create_lease(&ctx.consumer, &s2, &4, &500);
    now += 500;
    env.ledger().set_timestamp(now);
    ctx.registry.settle_lease(&ctx.provider, &l_rejected, &3);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &l_rejected, &evidence_hash(&env));
    ctx.registry
        .resolve_challenge(&ctx.admin, &l_rejected, &false);
    assert_eq!(
        ctx.registry.service_stats(&s2),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 3,
            total_payout: RATE * 5 * 3,
        }
    );

    // 5. Early cancellation approved on s2: counted immediately.
    let l_early = ctx.registry.create_lease(&ctx.consumer, &s2, &6, &1_000);
    ctx.registry.request_early_cancel(&ctx.consumer, &l_early);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &l_early, &2);
    assert_eq!(
        ctx.registry.service_stats(&s2),
        ServiceStats {
            settled_leases: 2,
            settled_calls: 5,
            total_payout: RATE * 5 * 5,
        }
    );

    // 6. Revoked expired lease on s1 and s2: excluded from both.
    let l_rev1 = ctx.registry.create_lease(&ctx.consumer, &s1, &8, &500);
    let l_rev2 = ctx.registry.create_lease(&ctx.consumer, &s2, &8, &500);
    now += 500 + GRACE + 1;
    env.ledger().set_timestamp(now);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &l_rev1);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &l_rev2);
    assert_eq!(
        ctx.registry.service_stats(&s1),
        ServiceStats {
            settled_leases: 2,
            settled_calls: 7,
            total_payout: RATE * 7,
        }
    );
    assert_eq!(
        ctx.registry.service_stats(&s2),
        ServiceStats {
            settled_leases: 2,
            settled_calls: 5,
            total_payout: RATE * 5 * 5,
        }
    );
}

#[test]
fn test_service_stats_change_only_when_settlement_is_finalized_or_upheld() {
    let env = Env::default();
    let mut now = 1_000;
    env.ledger().set_timestamp(now);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let initial_consumer = ctx.token.balance(&ctx.consumer);

    // A proposal and its challenge lifecycle must not count as paid revenue.
    let finalized = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &500);
    now += 500;
    env.ledger().set_timestamp(now);
    ctx.registry.settle_lease(&ctx.provider, &finalized, &4);
    let empty = ServiceStats {
        settled_leases: 0,
        settled_calls: 0,
        total_payout: 0,
    };
    assert_eq!(ctx.registry.service_stats(&service_id), empty);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &finalized, &evidence_hash(&env));
    assert_eq!(ctx.registry.service_stats(&service_id), empty);
    ctx.registry.cancel_challenge(&ctx.consumer, &finalized);
    assert_eq!(ctx.registry.service_stats(&service_id), empty);
    let consumer_after_create = ctx.token.balance(&ctx.consumer);
    now += CHALLENGE_WINDOW_SECS;
    env.ledger().set_timestamp(now);
    ctx.registry.finalize_settlement(&finalized);
    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 4,
            total_payout: RATE * 4,
        }
    );
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        consumer_after_create + RATE * 6
    );
    assert_eq!(initial_consumer - consumer_after_create, RATE * 10);

    // An upheld challenge increments the settled lease count once, but pays
    // zero calls and zero tokens to the provider.
    let upheld = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &500);
    now += 500;
    env.ledger().set_timestamp(now);
    ctx.registry.settle_lease(&ctx.provider, &upheld, &3);
    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 1,
            settled_calls: 4,
            total_payout: RATE * 4,
        }
    );
    ctx.registry
        .challenge_settlement(&ctx.consumer, &upheld, &evidence_hash(&env));
    assert_eq!(ctx.registry.service_stats(&service_id).settled_leases, 1);
    ctx.registry.resolve_challenge(&ctx.admin, &upheld, &true);
    assert_eq!(
        ctx.registry.service_stats(&service_id),
        ServiceStats {
            settled_leases: 2,
            settled_calls: 4,
            total_payout: RATE * 4,
        }
    );
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        consumer_after_create + RATE * 6
    );
}

// ---------------------------------------------------------------------------
// M-of-N threshold attestation (#311)
// ---------------------------------------------------------------------------

fn sign_usage_for_seed(
    env: &Env,
    registry: &Address,
    seed: &[u8; 32],
    lease_id: u64,
    service_id: u64,
    verified_calls: u32,
    valid_until: u64,
) -> AttestorSignature {
    let msg = usage_attestation_message(
        env,
        registry,
        lease_id,
        service_id,
        verified_calls,
        valid_until,
    );
    let len = msg.len() as usize;
    let mut buf = [0u8; 128];
    msg.copy_into_slice(&mut buf[..len]);
    let (pk, sig) = test_ed25519::sign(seed, &buf[..len]);
    AttestorSignature {
        signer: BytesN::from_array(env, &pk),
        signature: BytesN::from_array(env, &sig),
    }
}

/// Return four test seeds sorted by their resulting Ed25519 public key bytes,
/// so tests can construct canonical ascending and intentionally out-of-order
/// signature vectors deterministically.
fn sorted_test_seeds() -> [[u8; 32]; 4] {
    let mut pairs: [([u8; 32], [u8; 32]); 4] = [
        ([1u8; 32], test_ed25519::pubkey_from_seed(&[1u8; 32])),
        ([2u8; 32], test_ed25519::pubkey_from_seed(&[2u8; 32])),
        ([3u8; 32], test_ed25519::pubkey_from_seed(&[3u8; 32])),
        ([4u8; 32], test_ed25519::pubkey_from_seed(&[4u8; 32])),
    ];
    pairs.sort_by_key(|a| a.1);
    [pairs[0].0, pairs[1].0, pairs[2].0, pairs[3].0]
}

fn attestor_set_from_seeds(env: &Env, seeds: &[[u8; 32]], threshold: u32) -> AttestorSet {
    let mut attestors = Vec::new(env);
    for seed in seeds {
        let pk = test_ed25519::pubkey_from_seed(seed);
        attestors.push_back(BytesN::from_array(env, &pk));
    }
    AttestorSet {
        attestors,
        threshold,
    }
}

#[test]
fn test_threshold_attestors_config_validation_and_views() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let seeds = sorted_test_seeds();

    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
    assert_eq!(ctx.registry.get_service_attestors(&service_id), None);

    // Non-owner cannot configure threshold attestors.
    let outsider = Address::generate(&env);
    let valid_cfg = attestor_set_from_seeds(&env, &seeds[..3], 2);
    assert_eq!(
        ctx.registry
            .try_set_service_attestors(&outsider, &service_id, &Some(valid_cfg.clone())),
        Err(Ok(Error::Unauthorized))
    );

    // Empty set, threshold 0, threshold > len, duplicate key, and > MAX are rejected.
    assert_eq!(
        ctx.registry.try_set_service_attestors(
            &ctx.provider,
            &service_id,
            &Some(AttestorSet {
                attestors: Vec::new(&env),
                threshold: 1,
            }),
        ),
        Err(Ok(Error::InvalidAttestorConfig))
    );
    assert_eq!(
        ctx.registry.try_set_service_attestors(
            &ctx.provider,
            &service_id,
            &Some(attestor_set_from_seeds(&env, &seeds[..3], 0)),
        ),
        Err(Ok(Error::InvalidAttestorConfig))
    );
    assert_eq!(
        ctx.registry.try_set_service_attestors(
            &ctx.provider,
            &service_id,
            &Some(attestor_set_from_seeds(&env, &seeds[..3], 4)),
        ),
        Err(Ok(Error::InvalidAttestorConfig))
    );
    let dup_cfg = attestor_set_from_seeds(&env, &[seeds[0], seeds[1], seeds[0]], 2);
    assert_eq!(
        ctx.registry
            .try_set_service_attestors(&ctx.provider, &service_id, &Some(dup_cfg)),
        Err(Ok(Error::InvalidAttestorConfig))
    );

    let mut oversized = Vec::new(&env);
    for i in 0..=MAX_ATTESTOR_SET_SIZE {
        let mut s = [0u8; 32];
        s[0] = (i + 10) as u8;
        oversized.push_back(BytesN::from_array(
            &env,
            &test_ed25519::pubkey_from_seed(&s),
        ));
    }
    assert_eq!(
        ctx.registry.try_set_service_attestors(
            &ctx.provider,
            &service_id,
            &Some(AttestorSet {
                attestors: oversized,
                threshold: 1,
            }),
        ),
        Err(Ok(Error::InvalidAttestorConfig))
    );

    // Valid 2-of-3 config emits event and is readable via pure view.
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(valid_cfg.clone()));
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceAttestorsSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider: ctx.provider.clone(),
            config: Some(valid_cfg.clone()),
        },
    );
    assert_eq!(
        ctx.registry.get_service_attestors(&service_id),
        Some(valid_cfg)
    );
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
}

#[test]
fn test_threshold_attestation_happy_path_m_of_n_and_k_gt_m() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let seeds = sorted_test_seeds();

    // Configure 2-of-3 threshold attestors.
    let cfg = attestor_set_from_seeds(&env, &seeds[..3], 2);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(cfg));

    let lease_1 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let lease_2 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Expire both leases.
    env.ledger().set_timestamp(1_000 + 3_600);
    let valid_until = 1_000 + 4_000;

    // Lease 1: exactly M = 2 distinct valid signatures (seeds[0], seeds[2]).
    let mut sigs_1 = Vec::new(&env);
    sigs_1.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[0],
        lease_1,
        service_id,
        6,
        valid_until,
    ));
    sigs_1.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[2],
        lease_1,
        service_id,
        6,
        valid_until,
    ));
    ctx.registry.settle_lease_threshold_attested(
        &ctx.provider,
        &lease_1,
        &6,
        &ThresholdUsageAttestation {
            lease_id: lease_1,
            service_id,
            verified_calls: 6,
            valid_until,
            signatures: sigs_1,
        },
    );
    finalize_after_challenge_window(&env, &ctx, &lease_1);
    assert_eq!(ctx.token.balance(&ctx.provider), 6 * RATE);

    // Lease 2: K = 3 > M = 2 valid signatures also succeeds.
    let valid_until_2 = env.ledger().timestamp() + 500;
    let mut sigs_2 = Vec::new(&env);
    for s in &seeds[..3] {
        sigs_2.push_back(sign_usage_for_seed(
            &env,
            &ctx.registry_id(),
            s,
            lease_2,
            service_id,
            4,
            valid_until_2,
        ));
    }
    ctx.registry.settle_lease_threshold_attested(
        &ctx.provider,
        &lease_2,
        &4,
        &ThresholdUsageAttestation {
            lease_id: lease_2,
            service_id,
            verified_calls: 4,
            valid_until: valid_until_2,
            signatures: sigs_2,
        },
    );
    finalize_after_challenge_window(&env, &ctx, &lease_2);
    assert_eq!(ctx.token.balance(&ctx.provider), 10 * RATE);
}

#[test]
fn test_threshold_attestation_rejects_duplicate_unknown_insufficient_and_unsorted() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let seeds = sorted_test_seeds();

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(1_000 + 3_600);
    let valid_until = 1_000 + 4_000;

    // Before threshold configuration, threshold settlement is rejected with AttestorNotConfigured.
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: Vec::new(&env),
            },
        ),
        Err(Ok(Error::AttestorNotConfigured))
    );

    // Configure 2-of-3 from seeds[0..3]; seeds[3] is unknown.
    let cfg = attestor_set_from_seeds(&env, &seeds[..3], 2);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(cfg));

    let sig0 = sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[0],
        lease_id,
        service_id,
        5,
        valid_until,
    );
    let sig1 = sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[1],
        lease_id,
        service_id,
        5,
        valid_until,
    );
    let sig_unknown = sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[3],
        lease_id,
        service_id,
        5,
        valid_until,
    );

    // Plain settle_lease and single-key settle_lease_attested are blocked.
    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &5),
        Err(Ok(Error::AttestationRequired))
    );
    assert_eq!(
        ctx.registry.try_settle_lease_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &UsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signature: sig0.signature.clone(),
            },
        ),
        Err(Ok(Error::AttestationRequired))
    );

    // Insufficient count: 1 signature when threshold is 2.
    let mut one_sig = Vec::new(&env);
    one_sig.push_back(sig0.clone());
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: one_sig,
            },
        ),
        Err(Ok(Error::InsufficientAttestations))
    );

    // Duplicate signer: adjacent [sig0, sig0].
    let mut dup_adj = Vec::new(&env);
    dup_adj.push_back(sig0.clone());
    dup_adj.push_back(sig0.clone());
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: dup_adj,
            },
        ),
        Err(Ok(Error::DuplicateAttestorSignature))
    );

    // Duplicate signer: non-adjacent [sig0, sig1, sig0].
    let mut dup_non_adj = Vec::new(&env);
    dup_non_adj.push_back(sig0.clone());
    dup_non_adj.push_back(sig1.clone());
    dup_non_adj.push_back(sig0.clone());
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: dup_non_adj,
            },
        ),
        Err(Ok(Error::DuplicateAttestorSignature))
    );

    // Unknown signer key: [sig0, sig_unknown].
    let mut with_unknown = Vec::new(&env);
    with_unknown.push_back(sig0.clone());
    with_unknown.push_back(sig_unknown);
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: with_unknown,
            },
        ),
        Err(Ok(Error::UnknownAttestor))
    );

    // Out-of-order signers: [sig1, sig0].
    let mut unsorted = Vec::new(&env);
    unsorted.push_back(sig1.clone());
    unsorted.push_back(sig0.clone());
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: unsorted,
            },
        ),
        Err(Ok(Error::InvalidAttestorOrder))
    );

    // Stale valid_until and mismatched verified_calls / lease_id.
    let mut valid_sigs = Vec::new(&env);
    valid_sigs.push_back(sig0);
    valid_sigs.push_back(sig1);
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until: env.ledger().timestamp() - 1,
                signatures: valid_sigs.clone(),
            },
        ),
        Err(Ok(Error::AttestationStale))
    );
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &6,
            &ThresholdUsageAttestation {
                lease_id,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: valid_sigs.clone(),
            },
        ),
        Err(Ok(Error::AttestationMismatch))
    );
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_id,
            &5,
            &ThresholdUsageAttestation {
                lease_id: lease_id + 1,
                service_id,
                verified_calls: 5,
                valid_until,
                signatures: valid_sigs,
            },
        ),
        Err(Ok(Error::AttestationMismatch))
    );
}

#[test]
#[should_panic]
fn test_threshold_attestation_forged_signature_aborts() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let seeds = sorted_test_seeds();

    let cfg = attestor_set_from_seeds(&env, &seeds[..3], 2);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(cfg));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(1_000 + 3_600);
    let valid_until = 1_000 + 4_000;

    let sig0 = sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[0],
        lease_id,
        service_id,
        5,
        valid_until,
    );
    let sig1 = sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[1],
        lease_id,
        service_id,
        5,
        valid_until,
    );
    let mut forged_bytes = sig1.signature.to_array();
    forged_bytes[0] ^= 0x01;

    let mut sigs = Vec::new(&env);
    sigs.push_back(sig0);
    sigs.push_back(AttestorSignature {
        signer: sig1.signer,
        signature: BytesN::from_array(&env, &forged_bytes),
    });

    ctx.registry.settle_lease_threshold_attested(
        &ctx.provider,
        &lease_id,
        &5,
        &ThresholdUsageAttestation {
            lease_id,
            service_id,
            verified_calls: 5,
            valid_until,
            signatures: sigs,
        },
    );
}

#[test]
fn test_threshold_attestation_rotation_affects_unsettled_leases() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let seeds = sorted_test_seeds();

    // Create two leases under {0, 1, 2} with threshold 2.
    let initial_cfg = attestor_set_from_seeds(&env, &seeds[..3], 2);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(initial_cfg));
    let lease_1 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let lease_2 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Rotate set to {1, 2, 3} with threshold 2 while leases are unsettled.
    let rotated_cfg = attestor_set_from_seeds(&env, &seeds[1..4], 2);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(rotated_cfg));

    env.ledger().set_timestamp(1_000 + 3_600);
    let valid_until = 1_000 + 4_000;

    // Signature from rotated-out key seeds[0] fails with UnknownAttestor.
    let mut old_sigs = Vec::new(&env);
    old_sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[0],
        lease_1,
        service_id,
        7,
        valid_until,
    ));
    old_sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[1],
        lease_1,
        service_id,
        7,
        valid_until,
    ));
    assert_eq!(
        ctx.registry.try_settle_lease_threshold_attested(
            &ctx.provider,
            &lease_1,
            &7,
            &ThresholdUsageAttestation {
                lease_id: lease_1,
                service_id,
                verified_calls: 7,
                valid_until,
                signatures: old_sigs,
            },
        ),
        Err(Ok(Error::UnknownAttestor))
    );

    // Signatures from rotated set (seeds[1], seeds[3]) settle the unsettled lease.
    let mut rotated_sigs = Vec::new(&env);
    rotated_sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[1],
        lease_1,
        service_id,
        7,
        valid_until,
    ));
    rotated_sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[3],
        lease_1,
        service_id,
        7,
        valid_until,
    ));
    ctx.registry.settle_lease_threshold_attested(
        &ctx.provider,
        &lease_1,
        &7,
        &ThresholdUsageAttestation {
            lease_id: lease_1,
            service_id,
            verified_calls: 7,
            valid_until,
            signatures: rotated_sigs,
        },
    );
    finalize_after_challenge_window(&env, &ctx, &lease_1);
    assert_eq!(ctx.token.balance(&ctx.provider), 7 * RATE);

    // Consumer can always revoke expired unsettled lease regardless of threshold config.
    env.ledger().set_timestamp(1_000 + 3_600 + GRACE + 1);
    let consumer_before = ctx.token.balance(&ctx.consumer);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_2);
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        consumer_before + 10 * RATE
    );

    // Clearing threshold config restores plain settle_lease for unsettled leases.
    let lease_3 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &5, &600);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &None);
    assert_eq!(ctx.registry.get_service_attestors(&service_id), None);
    env.ledger().set_timestamp(env.ledger().timestamp() + 600);
    ctx.registry.settle_lease(&ctx.provider, &lease_3, &5);
    finalize_after_challenge_window(&env, &ctx, &lease_3);
    assert_eq!(ctx.token.balance(&ctx.provider), 12 * RATE);
}

#[test]
fn test_single_attestor_mode_remains_compatible_and_switches_cleanly() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let seeds = sorted_test_seeds();

    let single_pk = BytesN::from_array(&env, &test_ed25519::pubkey_from_seed(&seeds[0]));
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &Some(single_pk.clone()));
    assert_eq!(
        ctx.registry.get_service_attestor(&service_id),
        Some(single_pk)
    );

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(1_000 + 3_600);
    let valid_until = 1_000 + 4_000;

    // Single-attestor mode still settles via settle_lease_attested.
    let sig = sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[0],
        lease_id,
        service_id,
        8,
        valid_until,
    );
    ctx.registry.settle_lease_attested(
        &ctx.provider,
        &lease_id,
        &8,
        &UsageAttestation {
            lease_id,
            service_id,
            verified_calls: 8,
            valid_until,
            signature: sig.signature,
        },
    );
    finalize_after_challenge_window(&env, &ctx, &lease_id);
    assert_eq!(ctx.token.balance(&ctx.provider), 8 * RATE);

    // Switching single -> threshold clears single; switching threshold -> single clears threshold.
    let cfg = attestor_set_from_seeds(&env, &seeds[..2], 2);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(cfg.clone()));
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
    assert_eq!(ctx.registry.get_service_attestors(&service_id), Some(cfg));

    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &None);
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
    assert_eq!(ctx.registry.get_service_attestors(&service_id), None);
}

// ---------------------------------------------------------------------------
// Token decimals matrix (6, 7, 18 decimals & native SAC)
// ---------------------------------------------------------------------------

enum TokenBackend {
    CustomMock {
        decimals: u32,
        name: &'static str,
        symbol: &'static str,
    },
    NativeSac,
}

#[derive(Debug, PartialEq, Eq)]
struct LeaseShapeOutcome {
    settled_deposit: i128,
    settled_provider_payout: i128,
    settled_consumer_refund: i128,
    settled_status: LeaseStatus,
    early_cancel_deposit: i128,
    early_cancel_provider_payout: i128,
    early_cancel_consumer_refund: i128,
    early_cancel_status: LeaseStatus,
    revoked_deposit: i128,
    revoked_consumer_refund: i128,
    revoked_status: LeaseStatus,
    service_stats: ServiceStats,
}

fn setup_token_backend<'a>(
    env: &'a Env,
    backend: &TokenBackend,
    admin: &Address,
    consumer: &Address,
    funding: i128,
) -> (KeyLeaseRegistryClient<'a>, Address, token::Client<'a>) {
    let token_id = match backend {
        TokenBackend::CustomMock {
            decimals,
            name,
            symbol,
        } => {
            let id = env.register(MockToken, ());
            let mock = MockTokenClient::new(env, &id);
            mock.init_with_metadata(
                admin,
                decimals,
                &String::from_str(env, name),
                &String::from_str(env, symbol),
            );
            mock.mint(consumer, &funding);
            id
        }
        TokenBackend::NativeSac => {
            let sac = env.register_stellar_asset_contract_v2(admin.clone());
            let id = sac.address();
            token::StellarAssetClient::new(env, &id).mint(consumer, &funding);
            id
        }
    };

    let registry_id = env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(env, &registry_id);
    registry.init(admin);
    registry.set_token(admin, &token_id);

    let token_client = token::Client::new(env, &token_id);
    (registry, token_id, token_client)
}

fn mint_backend_tokens(
    env: &Env,
    backend: &TokenBackend,
    token_id: &Address,
    to: &Address,
    amount: i128,
) {
    match backend {
        TokenBackend::CustomMock { .. } => {
            MockTokenClient::new(env, token_id).mint(to, &amount);
        }
        TokenBackend::NativeSac => {
            token::StellarAssetClient::new(env, token_id).mint(to, &amount);
        }
    }
}

/// Run create -> settle -> finalize, early-cancel, and revoke paths on `backend`
/// for a given `rate_per_call` (in base units) and return the observed outcomes.
fn run_lease_lifecycle_matrix(backend: &TokenBackend, rate_per_call: i128) -> LeaseShapeOutcome {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_000);

    let admin = Address::generate(&env);
    let provider = Address::generate(&env);
    let consumer = Address::generate(&env);
    // 25 calls across three leases (10 + 10 + 5) plus headroom.
    let funding = rate_per_call * 30;

    let (registry, _token_id, token_client) =
        setup_token_backend(&env, backend, &admin, &consumer, funding);
    let expected_decimals = match backend {
        TokenBackend::CustomMock { decimals, .. } => *decimals,
        TokenBackend::NativeSac => 7,
    };
    assert_eq!(token_client.decimals(), expected_decimals);

    let service_id = registry.register_service(&provider, &rate_per_call, &endpoint_hash(&env));

    // 1. Create -> settle -> finalize path (10 calls allocated, 4 verified).
    let lease_settle = registry.create_lease(&consumer, &service_id, &10, &3_600);
    let settled_deposit = registry.get_lease(&lease_settle).locked_deposit;
    assert_eq!(settled_deposit, rate_per_call * 10);
    assert_eq!(token_client.balance(&registry.address), settled_deposit);
    assert_eq!(token_client.balance(&consumer), funding - settled_deposit);

    env.ledger().set_timestamp(4_601);
    registry.settle_lease(&provider, &lease_settle, &4);
    env.ledger().set_timestamp(4_601 + CHALLENGE_WINDOW_SECS);
    registry.finalize_settlement(&lease_settle);

    let settled_provider_payout = token_client.balance(&provider);
    let settled_consumer_refund = token_client.balance(&consumer) - (funding - settled_deposit);
    let settled_status = registry.lease_status(&lease_settle);
    assert_eq!(settled_provider_payout, rate_per_call * 4);
    assert_eq!(settled_consumer_refund, rate_per_call * 6);
    assert_eq!(settled_status, LeaseStatus::Settled);
    assert_eq!(token_client.balance(&registry.address), 0);

    // 2. Early-cancel path (10 calls allocated, 3 verified on approval).
    let provider_before_cancel = token_client.balance(&provider);
    let consumer_before_cancel = token_client.balance(&consumer);
    let lease_cancel = registry.create_lease(&consumer, &service_id, &10, &3_600);
    let early_cancel_deposit = registry.get_lease(&lease_cancel).locked_deposit;
    assert_eq!(early_cancel_deposit, rate_per_call * 10);

    registry.request_early_cancel(&consumer, &lease_cancel);
    registry.approve_early_cancel(&provider, &lease_cancel, &3);

    let early_cancel_provider_payout = token_client.balance(&provider) - provider_before_cancel;
    let early_cancel_consumer_refund =
        token_client.balance(&consumer) - (consumer_before_cancel - early_cancel_deposit);
    let early_cancel_status = registry.lease_status(&lease_cancel);
    assert_eq!(early_cancel_provider_payout, rate_per_call * 3);
    assert_eq!(early_cancel_consumer_refund, rate_per_call * 7);
    assert_eq!(early_cancel_status, LeaseStatus::Settled);
    assert_eq!(token_client.balance(&registry.address), 0);

    // 3. Revoke path (5 calls allocated, provider never settles before grace ends).
    let provider_before_revoke = token_client.balance(&provider);
    let consumer_before_revoke = token_client.balance(&consumer);
    let lease_revoke = registry.create_lease(&consumer, &service_id, &5, &3_600);
    let revoked_deposit = registry.get_lease(&lease_revoke).locked_deposit;
    assert_eq!(revoked_deposit, rate_per_call * 5);

    let revoke_at = registry.get_lease(&lease_revoke).expires_at + GRACE + 1;
    env.ledger().set_timestamp(revoke_at);
    registry.revoke_expired_lease(&consumer, &lease_revoke);

    let revoked_consumer_refund =
        token_client.balance(&consumer) - (consumer_before_revoke - revoked_deposit);
    let revoked_status = registry.lease_status(&lease_revoke);
    assert_eq!(token_client.balance(&provider), provider_before_revoke);
    assert_eq!(revoked_consumer_refund, revoked_deposit);
    assert_eq!(revoked_status, LeaseStatus::Revoked);
    assert_eq!(token_client.balance(&registry.address), 0);

    let service_stats = registry.service_stats(&service_id);
    assert_eq!(service_stats.settled_leases, 2);
    assert_eq!(service_stats.settled_calls, 7);
    assert_eq!(service_stats.total_payout, rate_per_call * 7);

    LeaseShapeOutcome {
        settled_deposit,
        settled_provider_payout,
        settled_consumer_refund,
        settled_status,
        early_cancel_deposit,
        early_cancel_provider_payout,
        early_cancel_consumer_refund,
        early_cancel_status,
        revoked_deposit,
        revoked_consumer_refund,
        revoked_status,
        service_stats,
    }
}

#[test]
fn test_lifecycle_matrix_across_6_7_and_18_decimal_sep41_tokens() {
    // 6-decimal token (e.g., USDC): 0.1 token/call = 100_000 base units.
    let six_dec = run_lease_lifecycle_matrix(
        &TokenBackend::CustomMock {
            decimals: 6,
            name: "Mock USDC",
            symbol: "MUSDC",
        },
        100_000,
    );
    assert_eq!(six_dec.settled_deposit, 1_000_000);
    assert_eq!(six_dec.settled_provider_payout, 400_000);
    assert_eq!(six_dec.settled_consumer_refund, 600_000);

    // 7-decimal token (Stellar standard): 0.1 token/call = 1_000_000 base units.
    let seven_dec = run_lease_lifecycle_matrix(
        &TokenBackend::CustomMock {
            decimals: 7,
            name: "KeyLease Mock Token",
            symbol: "KLMOCK",
        },
        1_000_000,
    );
    assert_eq!(seven_dec.settled_deposit, 10_000_000);
    assert_eq!(seven_dec.settled_provider_payout, 4_000_000);
    assert_eq!(seven_dec.settled_consumer_refund, 6_000_000);

    // 18-decimal token (e.g., ERC-20 style): 1e-9 token/call = 1_000_000_000 base units.
    // Because MAX_RATE_PER_CALL is 1e12 base units, 18-decimal listings operate in
    // sub-micro-token base-unit rates (at most 1e-6 whole tokens per call).
    let eighteen_dec = run_lease_lifecycle_matrix(
        &TokenBackend::CustomMock {
            decimals: 18,
            name: "Mock Wrapped ETH",
            symbol: "MWETH",
        },
        1_000_000_000,
    );
    assert_eq!(eighteen_dec.settled_deposit, 10_000_000_000);
    assert_eq!(eighteen_dec.settled_provider_payout, 4_000_000_000);
    assert_eq!(eighteen_dec.settled_consumer_refund, 6_000_000_000);
}

#[test]
fn test_same_lease_shapes_match_between_native_sac_and_sep41_tokens() {
    // Compare identical base-unit lease shapes across the native SAC (7 decimals)
    // and custom SEP-41 tokens with 6, 7, and 18 decimals: because the registry
    // operates purely in token base units without scaling by `decimals()`,
    // every backend must produce byte-for-byte identical escrow outcomes.
    let shared_rate = 1_000_000i128;
    let sac_outcome = run_lease_lifecycle_matrix(&TokenBackend::NativeSac, shared_rate);

    for (decimals, name, symbol) in [
        (6u32, "Mock USDC", "MUSDC"),
        (7u32, "KeyLease Mock Token", "KLMOCK"),
        (18u32, "Mock Wrapped ETH", "MWETH"),
    ] {
        let custom_outcome = run_lease_lifecycle_matrix(
            &TokenBackend::CustomMock {
                decimals,
                name,
                symbol,
            },
            shared_rate,
        );
        assert_eq!(
            custom_outcome, sac_outcome,
            "lease shape outcome for {decimals}-decimal SEP-41 token diverged from native SAC"
        );
    }
}

#[test]
fn test_caps_apply_in_base_units_across_decimals_and_sac() {
    // `MAX_RATE_PER_CALL` and `MAX_LEASE_DEPOSIT` are both 1_000_000_000_000 (10^12)
    // in the token's smallest base unit (`decimals()` is never queried by the
    // registry). Real-token consequence per decimal configuration:
    //   - 6 decimals  (1 token = 10^6  base units): cap = 1,000,000 whole tokens
    //   - 7 decimals  (1 token = 10^7  base units): cap =   100,000 whole tokens
    //   - 18 decimals (1 token = 10^18 base units): cap =  0.000001 whole tokens
    //     (so 1 whole 18-decimal token = 10^18 base units is rejected at listing).
    let backends = [
        TokenBackend::CustomMock {
            decimals: 6,
            name: "Mock USDC",
            symbol: "MUSDC",
        },
        TokenBackend::CustomMock {
            decimals: 7,
            name: "KeyLease Mock Token",
            symbol: "KLMOCK",
        },
        TokenBackend::CustomMock {
            decimals: 18,
            name: "Mock Wrapped ETH",
            symbol: "MWETH",
        },
        TokenBackend::NativeSac,
    ];

    for backend in backends {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().set_timestamp(1_000);

        let admin = Address::generate(&env);
        let provider = Address::generate(&env);
        let consumer = Address::generate(&env);

        let (registry, token_id, token_client) =
            setup_token_backend(&env, &backend, &admin, &consumer, MAX_LEASE_DEPOSIT);
        let decimals = token_client.decimals();
        let whole_token = 10i128.pow(decimals);

        // Rate cap applies in base units regardless of token decimals.
        assert_eq!(
            registry.try_register_service(
                &provider,
                &(MAX_RATE_PER_CALL + 1),
                &endpoint_hash(&env)
            ),
            Err(Ok(Error::RateTooHigh)),
            "decimals={decimals}: MAX_RATE_PER_CALL + 1 must fail"
        );
        let max_rate_service =
            registry.register_service(&provider, &MAX_RATE_PER_CALL, &endpoint_hash(&env));

        // 1 call at MAX_RATE_PER_CALL hits MAX_LEASE_DEPOSIT exactly and succeeds.
        let lease_at_cap = registry.create_lease(&consumer, &max_rate_service, &1, &3_600);
        assert_eq!(
            registry.get_lease(&lease_at_cap).locked_deposit,
            MAX_LEASE_DEPOSIT
        );

        // Fund consumer for another lease so rejections come from the cap, not balance.
        mint_backend_tokens(&env, &backend, &token_id, &consumer, MAX_LEASE_DEPOSIT + 1);
        assert_eq!(
            registry.try_create_lease(&consumer, &max_rate_service, &2, &3_600),
            Err(Ok(Error::DepositTooLarge)),
            "decimals={decimals}: 2 * MAX_RATE_PER_CALL exceeds MAX_LEASE_DEPOSIT"
        );

        // Composed product one base unit over MAX_LEASE_DEPOSIT (10_001 * 99_990_001).
        let sub_rate_service = registry.register_service(&provider, &10_001, &endpoint_hash(&env));
        assert_eq!(
            registry.try_create_lease(&consumer, &sub_rate_service, &99_990_001, &3_600),
            Err(Ok(Error::DepositTooLarge)),
            "decimals={decimals}: MAX_LEASE_DEPOSIT + 1 must fail"
        );

        // Real-token consequence checks:
        match decimals {
            6 => {
                // 1 whole 6-decimal token = 10^6 base units; 1,000,000 whole tokens == MAX_LEASE_DEPOSIT.
                assert_eq!(whole_token, 1_000_000);
                let one_token_svc =
                    registry.register_service(&provider, &whole_token, &endpoint_hash(&env));
                let million_tokens_lease =
                    registry.create_lease(&consumer, &one_token_svc, &1_000_000, &3_600);
                assert_eq!(
                    registry.get_lease(&million_tokens_lease).locked_deposit,
                    MAX_LEASE_DEPOSIT
                );
                assert_eq!(
                    registry.try_create_lease(&consumer, &one_token_svc, &1_000_001, &3_600),
                    Err(Ok(Error::DepositTooLarge))
                );
            }
            7 => {
                // 1 whole 7-decimal token = 10^7 base units; 100,000 whole tokens == MAX_LEASE_DEPOSIT.
                assert_eq!(whole_token, 10_000_000);
                let one_token_svc =
                    registry.register_service(&provider, &whole_token, &endpoint_hash(&env));
                let hundred_k_lease =
                    registry.create_lease(&consumer, &one_token_svc, &100_000, &3_600);
                assert_eq!(
                    registry.get_lease(&hundred_k_lease).locked_deposit,
                    MAX_LEASE_DEPOSIT
                );
                assert_eq!(
                    registry.try_create_lease(&consumer, &one_token_svc, &100_001, &3_600),
                    Err(Ok(Error::DepositTooLarge))
                );
            }
            18 => {
                // 1 whole 18-decimal token = 10^18 base units > MAX_RATE_PER_CALL (10^12),
                // so a whole-token per-call rate cannot be registered at all; only
                // sub-token base-unit rates (<= 10^-6 whole tokens) fit under the cap.
                assert_eq!(whole_token, 1_000_000_000_000_000_000);
                assert_eq!(
                    registry.try_register_service(&provider, &whole_token, &endpoint_hash(&env)),
                    Err(Ok(Error::RateTooHigh))
                );
            }
            other => panic!("unexpected decimals {other} in matrix"),
        }
    }
}

// ---------------------------------------------------------------------------
// Differential test: quote_lease vs create_lease
// ---------------------------------------------------------------------------

/// Deterministic SplitMix64 PRNG so randomized differential tests need no
/// external crate and remain reproducible across runs.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper_exclusive: u64) -> u64 {
        self.next_u64() % upper_exclusive
    }
}

#[derive(Default)]
struct QuoteDiffCoverage {
    valid: usize,
    invalid_calls: usize,
    invalid_duration: usize,
    duration_too_long: usize,
    service_not_found: usize,
    service_inactive: usize,
    invalid_rate: usize,
    deposit_too_large: usize,
    overflow: usize,
}

impl QuoteDiffCoverage {
    fn record_error(&mut self, err: Error) {
        match err {
            Error::InvalidCalls => self.invalid_calls += 1,
            Error::InvalidDuration => self.invalid_duration += 1,
            Error::DurationTooLong => self.duration_too_long += 1,
            Error::ServiceNotFound => self.service_not_found += 1,
            Error::ServiceInactive => self.service_inactive += 1,
            Error::InvalidRate => self.invalid_rate += 1,
            Error::DepositTooLarge => self.deposit_too_large += 1,
            Error::Overflow => self.overflow += 1,
            other => panic!("unexpected error in differential quote/create test: {other:?}"),
        }
    }
}

struct QuoteCase {
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
    ledger_time: u64,
}

fn verify_quote_create_equivalence(
    env: &Env,
    ctx: &Ctx,
    case: &QuoteCase,
    coverage: &mut QuoteDiffCoverage,
    case_idx: usize,
) {
    let QuoteCase {
        service_id,
        requested_calls,
        duration_secs,
        ledger_time,
    } = *case;
    env.ledger().set_timestamp(ledger_time);

    let leases_before = ctx.registry.lease_count();
    let services_before = ctx.registry.service_count();
    let consumer_bal_before = ctx.token.balance(&ctx.consumer);
    let registry_bal_before = ctx.token.balance(&ctx.registry_id());
    let service_key = DataKey::Service(service_id);
    let service_exists = env.as_contract(&ctx.registry_id(), || {
        env.storage().persistent().has(&service_key)
    });
    let service_ttl_before =
        service_exists.then(|| persistent_ttl(env, &ctx.registry_id(), &service_key));
    let next_lease_key = DataKey::Lease(leases_before + 1);
    let next_lease_existed_before = env.as_contract(&ctx.registry_id(), || {
        env.storage().persistent().has(&next_lease_key)
    });

    let quote_res = ctx
        .registry
        .try_quote_lease(&service_id, &requested_calls, &duration_secs);

    // `quote_lease` must be a pure read: no new leases, no counter bump, no
    // balance change, no events, and no TTL extension on the service entry.
    assert_eq!(
        ctx.registry.lease_count(),
        leases_before,
        "case {case_idx}: quote_lease mutated lease_count"
    );
    assert_eq!(
        ctx.registry.service_count(),
        services_before,
        "case {case_idx}: quote_lease mutated service_count"
    );
    assert_eq!(
        ctx.token.balance(&ctx.consumer),
        consumer_bal_before,
        "case {case_idx}: quote_lease mutated consumer balance"
    );
    assert_eq!(
        ctx.token.balance(&ctx.registry_id()),
        registry_bal_before,
        "case {case_idx}: quote_lease mutated registry balance"
    );
    assert!(
        env.events().all().events().is_empty(),
        "case {case_idx}: quote_lease emitted events"
    );
    let next_lease_existed_after = env.as_contract(&ctx.registry_id(), || {
        env.storage().persistent().has(&next_lease_key)
    });
    assert_eq!(
        next_lease_existed_after, next_lease_existed_before,
        "case {case_idx}: quote_lease wrote a lease storage entry"
    );
    if let Some(ttl_before) = service_ttl_before {
        let ttl_after = persistent_ttl(env, &ctx.registry_id(), &service_key);
        assert_eq!(
            ttl_after, ttl_before,
            "case {case_idx}: quote_lease changed service TTL"
        );
    }

    match quote_res {
        Ok(Ok(quote)) => {
            coverage.valid += 1;
            // Ensure consumer holds enough tokens so valid quotes test
            // deposit/expiry equivalence rather than test-setup poverty.
            let current_bal = ctx.token.balance(&ctx.consumer);
            if current_bal < quote.locked_deposit {
                ctx.token
                    .mint(&ctx.consumer, &(quote.locked_deposit - current_bal));
            }
            let bal_pre_create = ctx.token.balance(&ctx.consumer);

            let lease_id = ctx.registry.create_lease(
                &ctx.consumer,
                &service_id,
                &requested_calls,
                &duration_secs,
            );
            let lease = ctx.registry.get_lease(&lease_id);

            assert_eq!(
                lease.locked_deposit, quote.locked_deposit,
                "case {case_idx}: quoted deposit != created lease locked_deposit"
            );
            assert_eq!(
                lease.expires_at, quote.expires_at,
                "case {case_idx}: quoted expiry != created lease expires_at"
            );
            assert_eq!(
                lease.allocated_calls, requested_calls,
                "case {case_idx}: allocated_calls mismatch"
            );
            assert_eq!(
                ctx.token.balance(&ctx.consumer),
                bal_pre_create - quote.locked_deposit,
                "case {case_idx}: consumer debit != quoted deposit"
            );
        }
        Err(Ok(expected_err)) => {
            coverage.record_error(expected_err);
            let create_res = ctx.registry.try_create_lease(
                &ctx.consumer,
                &service_id,
                &requested_calls,
                &duration_secs,
            );
            assert_eq!(
                create_res,
                Err(Ok(expected_err)),
                "case {case_idx}: create_lease error diverged from quote_lease \
                 (service={service_id}, calls={requested_calls}, duration={duration_secs}, now={ledger_time})"
            );
            assert_eq!(
                ctx.registry.lease_count(),
                leases_before,
                "case {case_idx}: failed create_lease bumped lease_count"
            );
        }
        other => panic!("case {case_idx}: unexpected quote_lease outcome: {other:?}"),
    }
}

#[test]
fn test_differential_quote_lease_matches_create_lease_over_randomized_inputs() {
    const SEED: u64 = 0x5EED_0316_2026_0001;
    let mut rng = SplitMix64(SEED);

    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);

    // Register services covering rate boundaries plus randomized rates.
    let mut service_ids: [u64; 18] = [0; 18];
    let fixed_rates: [i128; 8] = [
        1,
        2,
        100,
        10_001,
        MAX_RATE_PER_CALL / 2,
        MAX_RATE_PER_CALL / 2 + 1,
        MAX_RATE_PER_CALL - 1,
        MAX_RATE_PER_CALL,
    ];
    for (idx, rate) in fixed_rates.iter().enumerate() {
        service_ids[idx] = register_service_at(&env, &ctx, *rate);
    }
    for slot in service_ids.iter_mut().skip(8).take(6) {
        let random_rate = 1 + (rng.gen_range(MAX_RATE_PER_CALL as u64) as i128);
        *slot = register_service_at(&env, &ctx, random_rate);
    }

    // Inactive service.
    let inactive_id = register_service_at(&env, &ctx, 1_000);
    ctx.registry
        .set_service_active(&ctx.provider, &inactive_id, &false);
    service_ids[14] = inactive_id;

    // Seed two edge-case services in storage (zero rate & overflowing rate) to
    // verify `InvalidRate` and `checked_mul` `Overflow` parity as well.
    let zero_rate_id = register_service_at(&env, &ctx, 1);
    let overflow_rate_id = register_service_at(&env, &ctx, 1);
    env.as_contract(&ctx.registry_id(), || {
        let mut zero_svc: Service = env
            .storage()
            .persistent()
            .get(&DataKey::Service(zero_rate_id))
            .unwrap();
        zero_svc.rate_per_call = 0;
        env.storage()
            .persistent()
            .set(&DataKey::Service(zero_rate_id), &zero_svc);

        let mut overflow_svc: Service = env
            .storage()
            .persistent()
            .get(&DataKey::Service(overflow_rate_id))
            .unwrap();
        overflow_svc.rate_per_call = i128::MAX;
        env.storage()
            .persistent()
            .set(&DataKey::Service(overflow_rate_id), &overflow_svc);
    });
    service_ids[15] = zero_rate_id;
    service_ids[16] = overflow_rate_id;
    // Unknown service id.
    service_ids[17] = 999_999;

    let mut coverage = QuoteDiffCoverage::default();

    // First check deterministic boundary combinations explicitly, then 220 seeded
    // randomized cases mixing boundaries and uniform samples.
    let explicit_cases: [(u64, u32, u64, u64); 12] = [
        (service_ids[0], 0, 3_600, 1_000),
        (service_ids[0], 10, 0, 1_000),
        (service_ids[0], 10, MAX_LEASE_DURATION_SECS + 1, 1_000),
        (service_ids[0], 10, MAX_LEASE_DURATION_SECS, 1_000),
        (service_ids[14], 10, 3_600, 1_000),
        (service_ids[17], 10, 3_600, 1_000),
        (service_ids[15], 10, 3_600, 1_000),
        (service_ids[16], 2, 3_600, 1_000),
        (service_ids[3], 99_990_001, 3_600, 1_000),
        (service_ids[7], 1, 3_600, 1_000),
        (service_ids[7], 2, 3_600, 1_000),
        (service_ids[0], 1, 1, u64::MAX),
    ];
    for (idx, &(service_id, requested_calls, duration_secs, ledger_time)) in
        explicit_cases.iter().enumerate()
    {
        verify_quote_create_equivalence(
            &env,
            &ctx,
            &QuoteCase {
                service_id,
                requested_calls,
                duration_secs,
                ledger_time,
            },
            &mut coverage,
            idx,
        );
    }

    for i in 0..220usize {
        let service_id = service_ids[rng.gen_range(service_ids.len() as u64) as usize];
        let requested_calls = match rng.gen_range(6) {
            0 => 0,
            1 => 1,
            2 => 2,
            3 => u32::MAX,
            4 => 1 + (rng.gen_range(10_000) as u32),
            _ => 1 + (rng.next_u64() as u32),
        };
        let duration_secs = match rng.gen_range(6) {
            0 => 0,
            1 => 1,
            2 => MAX_LEASE_DURATION_SECS,
            3 => MAX_LEASE_DURATION_SECS + 1,
            4 => 1 + rng.gen_range(MAX_LEASE_DURATION_SECS),
            _ => 1 + rng.gen_range(MAX_LEASE_DURATION_SECS * 2),
        };
        let ledger_time = match rng.gen_range(5) {
            0 => 0,
            1 => u64::MAX - MAX_LEASE_DURATION_SECS,
            2 => u64::MAX - (rng.gen_range(MAX_LEASE_DURATION_SECS) + 1),
            3 => u64::MAX,
            _ => rng.gen_range(10_000_000),
        };
        verify_quote_create_equivalence(
            &env,
            &ctx,
            &QuoteCase {
                service_id,
                requested_calls,
                duration_secs,
                ledger_time,
            },
            &mut coverage,
            explicit_cases.len() + i,
        );
    }

    assert!(coverage.valid > 0, "expected valid quote/create cases");
    assert!(coverage.invalid_calls > 0, "expected InvalidCalls cases");
    assert!(
        coverage.invalid_duration > 0,
        "expected InvalidDuration cases"
    );
    assert!(
        coverage.duration_too_long > 0,
        "expected DurationTooLong cases"
    );
    assert!(
        coverage.service_not_found > 0,
        "expected ServiceNotFound cases"
    );
    assert!(
        coverage.service_inactive > 0,
        "expected ServiceInactive cases"
    );
    assert!(coverage.invalid_rate > 0, "expected InvalidRate cases");
    assert!(
        coverage.deposit_too_large > 0,
        "expected DepositTooLarge cases"
    );
    assert!(coverage.overflow > 0, "expected Overflow cases");

    // Also verify TokenNotSet parity over randomized valid-shape inputs when no
    // escrow token is configured on the registry.
    let no_token_env = Env::default();
    no_token_env.mock_all_auths();
    let admin = Address::generate(&no_token_env);
    let provider = Address::generate(&no_token_env);
    let consumer = Address::generate(&no_token_env);
    let registry_id = no_token_env.register(KeyLeaseRegistry, ());
    let registry = KeyLeaseRegistryClient::new(&no_token_env, &registry_id);
    registry.init(&admin);
    let sid = registry.register_service(&provider, &RATE, &endpoint_hash(&no_token_env));

    for _ in 0..15 {
        let calls = 1 + (rng.gen_range(500) as u32);
        let duration = 1 + rng.gen_range(MAX_LEASE_DURATION_SECS);
        let now = rng.gen_range(10_000_000);
        no_token_env.ledger().set_timestamp(now);
        assert_eq!(
            registry.try_quote_lease(&sid, &calls, &duration),
            Err(Ok(Error::TokenNotSet))
        );
        assert_eq!(
            registry.try_create_lease(&consumer, &sid, &calls, &duration),
            Err(Ok(Error::TokenNotSet))
        );
    }
}

// ---------------------------------------------------------------------------
// Revocation re-entrancy and single-attestor settlement (#250-#253)
// ---------------------------------------------------------------------------

/// #250. A hostile token calls back into `revoke_expired_lease` while the
/// refund is being transferred.
///
/// Soroban forbids a contract from being re-entered while it is on the call
/// stack, so the host rejects the callback before the registry runs: the
/// token observes a host error, not a registry error code. The registry's own
/// guard is the checks-effects-interactions order (lease marked settled and
/// revoked before the transfer), which this test shows by the lease ending
/// `Revoked` with one refund, and by a later direct revoke returning
/// `LeaseAlreadySettled`.
#[test]
fn test_reentrant_revoke_is_rejected_and_refunds_exactly_once() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_hostile(&env);
    let registry_before = ctx.token.balance(&ctx.registry_id());
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let deposit = RATE * 10;
    assert_eq!(
        ctx.token.balance(&ctx.registry_id()),
        registry_before + deposit
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - deposit);

    ctx.token.arm_reentry(
        &ctx.registry_id(),
        &ReentryTarget::RevokeExpiredLease(ctx.consumer.clone(), lease_id),
    );
    env.ledger().set_timestamp(4_600 + GRACE + 1);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    // The callback was rejected, by the host rather than by registry code.
    assert!(ctx.token.blocked());
    assert_eq!(ctx.token.reentry_error(), None);

    // Exactly one refund; the escrow is back to its value before the lease.
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), registry_before);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Revoked);
    assert!(ctx.registry.get_lease(&lease_id).settled);

    // The state committed before the transfer is what a second revoke hits.
    assert_eq!(
        ctx.registry
            .try_revoke_expired_lease(&ctx.consumer, &lease_id),
        Err(Ok(Error::LeaseAlreadySettled))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
}

/// An attestation over its own fields, signed with `seed`.
fn signed_attestation(
    env: &Env,
    registry: &Address,
    seed: &[u8; 32],
    lease_id: u64,
    service_id: u64,
    verified_calls: u32,
    valid_until: u64,
) -> UsageAttestation {
    let sig = sign_usage_for_seed(
        env,
        registry,
        seed,
        lease_id,
        service_id,
        verified_calls,
        valid_until,
    );
    UsageAttestation {
        lease_id,
        service_id,
        verified_calls,
        valid_until,
        signature: sig.signature,
    }
}

fn attestor_key(env: &Env, seed: &[u8; 32]) -> Option<BytesN<32>> {
    Some(BytesN::from_array(
        env,
        &test_ed25519::pubkey_from_seed(seed),
    ))
}

const ATTESTOR_A: [u8; 32] = [11u8; 32];
const ATTESTOR_B: [u8; 32] = [22u8; 32];

/// A lease on a service whose attestor is `seed`, past expiry so it can be
/// settled. Returns `(ctx, service_id, lease_id)`.
fn attested_lease<'a>(env: &'a Env, seed: &[u8; 32]) -> (Ctx<'a>, u64, u64) {
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(env);
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &attestor_key(env, seed));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(1_000 + 3_600);
    (ctx, service_id, lease_id)
}

/// Snapshot of everything a rejected settlement must leave unchanged.
fn settle_state(ctx: &Ctx, lease_id: u64) -> (Lease, LeaseStatus, i128, i128, i128) {
    (
        ctx.registry.get_lease(&lease_id),
        ctx.registry.lease_status(&lease_id),
        ctx.token.balance(&ctx.registry_id()),
        ctx.token.balance(&ctx.provider),
        ctx.token.balance(&ctx.consumer),
    )
}

/// #251. Each of `lease_id`, `service_id` and `verified_calls` is checked
/// against the call independently. Every mismatched attestation is validly
/// signed by the configured attestor over its own fields, so the mismatch is
/// the only reason it can fail.
#[test]
fn test_attestation_mismatch_table() {
    let env = Env::default();
    let (ctx, service_id, lease_id) = attested_lease(&env, &ATTESTOR_A);
    let valid_until = env.ledger().timestamp() + 100;
    let calls = 7u32;

    let cases: [(&str, u64, u64, u32); 3] = [
        ("lease_id", lease_id + 1, service_id, calls),
        ("service_id", lease_id, service_id + 1, calls),
        ("verified_calls", lease_id, service_id, calls - 1),
    ];
    for (field, att_lease, att_service, att_calls) in cases {
        let before = settle_state(&ctx, lease_id);
        let attestation = signed_attestation(
            &env,
            &ctx.registry_id(),
            &ATTESTOR_A,
            att_lease,
            att_service,
            att_calls,
            valid_until,
        );
        assert_eq!(
            ctx.registry
                .try_settle_lease_attested(&ctx.provider, &lease_id, &calls, &attestation),
            Err(Ok(Error::AttestationMismatch)),
            "mismatched {field} must be rejected"
        );
        assert_eq!(
            settle_state(&ctx, lease_id),
            before,
            "{field}: state changed"
        );
        assert!(
            env.events().all().events().is_empty(),
            "{field}: event emitted"
        );
    }

    // Right fields, but signed by a key that is not the service's attestor:
    // the host signature check aborts the call before any write.
    let before = settle_state(&ctx, lease_id);
    let wrong_key = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_B,
        lease_id,
        service_id,
        calls,
        valid_until,
    );
    assert!(ctx
        .registry
        .try_settle_lease_attested(&ctx.provider, &lease_id, &calls, &wrong_key)
        .is_err());
    assert_eq!(settle_state(&ctx, lease_id), before);

    // Control: every field matches and the attestor signed it.
    let valid = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        calls,
        valid_until,
    );
    ctx.registry
        .settle_lease_attested(&ctx.provider, &lease_id, &calls, &valid);
    assert_eq!(ctx.registry.get_lease(&lease_id).used_calls, calls);
    assert_eq!(ctx.registry.lease_status(&lease_id), LeaseStatus::Settled);
}

/// #252. `valid_until` is inclusive: accepted when it equals the ledger
/// timestamp, `AttestationStale` one second earlier.
#[test]
fn test_attestation_valid_until_boundary() {
    let env = Env::default();
    let (ctx, service_id, lease_id) = attested_lease(&env, &ATTESTOR_A);
    let now = env.ledger().timestamp();

    let stale = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        4,
        now - 1,
    );
    let before = settle_state(&ctx, lease_id);
    assert_eq!(
        ctx.registry
            .try_settle_lease_attested(&ctx.provider, &lease_id, &4, &stale),
        Err(Ok(Error::AttestationStale))
    );
    assert!(env.events().all().events().is_empty());
    // Still expired and unsettled, so still settleable.
    assert_eq!(settle_state(&ctx, lease_id), before);
    assert_eq!(before.1, LeaseStatus::Expired);
    assert!(!before.0.settled);

    let at_boundary = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        4,
        now,
    );
    ctx.registry
        .settle_lease_attested(&ctx.provider, &lease_id, &4, &at_boundary);
    assert!(ctx.registry.get_lease(&lease_id).settled);
    assert_eq!(ctx.registry.get_lease(&lease_id).used_calls, 4);
}

/// #253. Rotating a service from attestor A to B makes A's signatures
/// unusable, B's usable, and clearing the attestor re-enables plain
/// `settle_lease`.
#[test]
fn test_attestor_rotation_invalidates_previous_attestor() {
    let env = Env::default();
    let (ctx, service_id, first) = attested_lease(&env, &ATTESTOR_A);
    let now = env.ledger().timestamp();
    let valid_until = now + 100;

    // Lease 1 settles with A.
    let a1 = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        first,
        service_id,
        5,
        valid_until,
    );
    ctx.registry
        .settle_lease_attested(&ctx.provider, &first, &5, &a1);
    assert!(ctx.registry.get_lease(&first).settled);

    // Lease 2: rotate to B. A's attestation for it no longer verifies.
    let second = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &60);
    env.ledger().set_timestamp(now + 60);
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &attestor_key(&env, &ATTESTOR_B));
    let a2 = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        second,
        service_id,
        6,
        valid_until,
    );
    let before = settle_state(&ctx, second);
    assert!(ctx
        .registry
        .try_settle_lease_attested(&ctx.provider, &second, &6, &a2)
        .is_err());
    assert_eq!(settle_state(&ctx, second), before);

    let b2 = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_B,
        second,
        service_id,
        6,
        valid_until,
    );
    ctx.registry
        .settle_lease_attested(&ctx.provider, &second, &6, &b2);
    assert!(ctx.registry.get_lease(&second).settled);

    // Lease 3: with an attestor set, plain settle is refused; clearing it
    // makes plain settle work again.
    let third = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &60);
    env.ledger().set_timestamp(now + 120);
    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &third, &3),
        Err(Ok(Error::AttestationRequired))
    );
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &None);
    ctx.registry.settle_lease(&ctx.provider, &third, &3);
    assert!(ctx.registry.get_lease(&third).settled);
    assert_eq!(ctx.registry.get_lease(&third).used_calls, 3);
}

// ---------------------------------------------------------------------------
// set_service_attestor authorization, events and error paths (#254)
// ---------------------------------------------------------------------------

#[test]
fn test_set_service_attestor_rejects_non_provider_and_unknown_service_without_event() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let outsider = Address::generate(&env);
    let key = attestor_key(&env, &ATTESTOR_A);

    // A caller that is not the service's provider gets Unauthorized and no event.
    assert_eq!(
        ctx.registry
            .try_set_service_attestor(&outsider, &service_id, &key),
        Err(Ok(Error::Unauthorized))
    );
    assert!(env.events().all().events().is_empty());
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);

    // The provider of one service cannot set another provider's attestor.
    let other_service =
        ctx.registry
            .register_service(&Address::generate(&env), &RATE, &endpoint_hash(&env));
    assert_eq!(
        ctx.registry
            .try_set_service_attestor(&ctx.provider, &other_service, &key),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(ctx.registry.get_service_attestor(&other_service), None);

    // An unknown service fails with ServiceNotFound and emits nothing.
    assert_eq!(
        ctx.registry
            .try_set_service_attestor(&ctx.provider, &(service_id + 10), &key),
        Err(Ok(Error::ServiceNotFound))
    );
    assert!(env.events().all().events().is_empty());
}

#[test]
fn test_set_service_attestor_emits_event_on_set_rotate_and_clear() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let key_a = attestor_key(&env, &ATTESTOR_A);
    let key_b = attestor_key(&env, &ATTESTOR_B);

    // Setting a key announces it with service_attestor_set.
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &key_a);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceAttestorSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider: ctx.provider.clone(),
            attestor: key_a.clone(),
        },
    );
    assert_eq!(ctx.registry.get_service_attestor(&service_id), key_a);

    // Rotating announces the new key.
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &key_b);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceAttestorSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider: ctx.provider.clone(),
            attestor: key_b.clone(),
        },
    );
    assert_eq!(ctx.registry.get_service_attestor(&service_id), key_b);

    // Clearing announces an absent attestor and removes the requirement.
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &None);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceAttestorSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider: ctx.provider.clone(),
            attestor: None,
        },
    );
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
}

#[test]
fn test_set_service_attestor_rejects_zero_key_and_keeps_valid_and_clear_paths() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let zero = BytesN::from_array(&env, &[0u8; 32]);

    // An all-zero key cannot verify any Ed25519 signature, so it is rejected
    // without writing storage or emitting an event.
    assert_eq!(
        ctx.registry
            .try_set_service_attestor(&ctx.provider, &service_id, &Some(zero)),
        Err(Ok(Error::InvalidAttestorKey))
    );
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
    assert!(env.events().all().events().is_empty());

    // A valid nonzero key still configures the attestor.
    let valid = attestor_key(&env, &ATTESTOR_A);
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &valid);
    assert_eq!(ctx.registry.get_service_attestor(&service_id), valid);

    // One nonzero byte anywhere is enough to be a real key.
    let mut single_nonzero = [0u8; 32];
    single_nonzero[31] = 1;
    let single_key = Some(BytesN::from_array(&env, &single_nonzero));
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &single_key);
    assert_eq!(ctx.registry.get_service_attestor(&service_id), single_key);

    // None still clears the attestor.
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &None);
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
}

#[test]
fn test_protocol_constants_view_pins_every_constant_without_ttl_extension() {
    let env = Env::default();
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    advance_until_bump_is_due(&env, LEDGER_BUMP_EXTEND);

    let constants = ctx.registry.get_protocol_constants();
    assert_eq!(
        constants,
        crate::ProtocolConstants {
            settle_grace_period_secs: crate::SETTLE_GRACE_PERIOD_SECS,
            challenge_window_secs: crate::CHALLENGE_WINDOW_SECS,
            upgrade_delay_secs: crate::UPGRADE_DELAY_SECS,
            admin_transfer_window_secs: crate::ADMIN_TRANSFER_WINDOW_SECS,
            max_lease_duration_secs: crate::MAX_LEASE_DURATION_SECS,
            max_lease_deposit: crate::MAX_LEASE_DEPOSIT,
            max_rate_per_call: crate::MAX_RATE_PER_CALL,
            max_protocol_fee_bps: crate::MAX_PROTOCOL_FEE_BPS,
            basis_points_denominator: crate::BASIS_POINTS_DENOMINATOR,
            max_page_size: crate::MAX_PAGE_SIZE,
            max_revoke_batch: crate::MAX_REVOKE_BATCH,
            max_bump_batch: crate::MAX_BUMP_BATCH,
            max_finalize_batch: crate::MAX_FINALIZE_BATCH,
            max_attestor_set_size: crate::MAX_ATTESTOR_SET_SIZE,
        }
    );
    assert_eq!(constants.settle_grace_period_secs, 86_400);
    assert_eq!(constants.challenge_window_secs, 86_400);
    assert_eq!(constants.upgrade_delay_secs, 86_400);
    assert_eq!(constants.admin_transfer_window_secs, 604_800);
    assert_eq!(constants.max_lease_duration_secs, 2_592_000);
    assert_eq!(constants.max_lease_deposit, 1_000_000_000_000);
    assert_eq!(constants.max_rate_per_call, 1_000_000_000_000);
    assert_eq!(constants.max_protocol_fee_bps, 1_000);
    assert_eq!(constants.basis_points_denominator, 10_000);
    assert_eq!(constants.max_page_size, 100);
    assert_eq!(constants.max_revoke_batch, 12);
    assert_eq!(constants.max_bump_batch, 20);
    assert_eq!(constants.max_finalize_batch, 5);
    assert_eq!(constants.max_attestor_set_size, 16);

    // The view is pure: it reads no storage and extends no TTL.
    let (bumps, writes, rent) = last_invocation(&env);
    assert_eq!(bumps, 0, "get_protocol_constants extended a storage TTL");
    assert_eq!(writes, 0, "get_protocol_constants wrote the ledger");
    assert_eq!(rent, 0, "get_protocol_constants charged the caller rent");
    assert_eq!(ctx.registry.get_service_attestor(&service_id), None);
}

// ---------------------------------------------------------------------------
// End-to-end attested settlement (#266)
// ---------------------------------------------------------------------------

#[test]
fn test_attested_settlement_matches_plain_settlement_payout_fee_and_refund() {
    let seed = [42u8; 32];
    let calls = 6u32;

    // --- Attested settlement with a real Ed25519 signature ---
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let fee_recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(fee_recipient.clone()));

    // Generate the attestor's Ed25519 key pair and register its public key.
    let public_key_bytes = test_ed25519::pubkey_from_seed(&seed);
    let public_key = BytesN::from_array(&env, &public_key_bytes);
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &Some(public_key));

    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(1_000 + 3_600);
    let valid_until = env.ledger().timestamp() + 100;

    // Build the canonical message and sign its raw bytes with Ed25519.
    let message = usage_attestation_message(
        &env,
        &ctx.registry_id(),
        lease_id,
        service_id,
        calls,
        valid_until,
    );
    let len = message.len() as usize;
    let mut buf = [0u8; 128];
    message.copy_into_slice(&mut buf[..len]);
    let (signer, signature) = test_ed25519::sign(&seed, &buf[..len]);
    assert_eq!(signer, public_key_bytes);
    let attestation = UsageAttestation {
        lease_id,
        service_id,
        verified_calls: calls,
        valid_until,
        signature: BytesN::from_array(&env, &signature),
    };
    ctx.registry
        .settle_lease_attested(&ctx.provider, &lease_id, &calls, &attestation);

    // The lease settles and the proposal splits escrow like a plain settlement.
    assert!(ctx.registry.get_lease(&lease_id).settled);
    let attested = ctx.registry.get_settlement(&lease_id);
    assert_eq!(attested.verified_calls, calls);
    assert_eq!(attested.payout, 585);
    assert_eq!(attested.refund, 400);
    finalize_after_challenge_window(&env, &ctx, &lease_id);
    let attested_split = (
        ctx.token.balance(&ctx.provider),
        ctx.token.balance(&fee_recipient),
        ctx.token.balance(&ctx.consumer),
    );
    assert_eq!(attested_split, (585, 15, FUNDING - 600));
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);

    // --- Plain settlement with identical inputs ---
    let env_plain = Env::default();
    env_plain.ledger().set_timestamp(1_000);
    let (ctx_plain, service_plain) = setup_with_service(&env_plain);
    let fee_recipient_plain = Address::generate(&env_plain);
    ctx_plain
        .registry
        .set_protocol_fee(&ctx_plain.admin, &250, &Some(fee_recipient_plain.clone()));
    let lease_plain =
        ctx_plain
            .registry
            .create_lease(&ctx_plain.consumer, &service_plain, &10, &3_600);
    env_plain.ledger().set_timestamp(1_000 + 3_600);
    ctx_plain
        .registry
        .settle_lease(&ctx_plain.provider, &lease_plain, &calls);
    let plain = ctx_plain.registry.get_settlement(&lease_plain);
    finalize_after_challenge_window(&env_plain, &ctx_plain, &lease_plain);
    let plain_split = (
        ctx_plain.token.balance(&ctx_plain.provider),
        ctx_plain.token.balance(&fee_recipient_plain),
        ctx_plain.token.balance(&ctx_plain.consumer),
    );

    assert_eq!(attested.payout, plain.payout);
    assert_eq!(attested.refund, plain.refund);
    assert_eq!(attested_split, plain_split);
}

#[test]
fn test_attested_settlement_rejects_missing_attestor_and_plain_settlement_when_attested() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(1_000 + 3_600);

    // A service with no attestor rejects the attested entry point.
    let unattested_attempt = UsageAttestation {
        lease_id,
        service_id,
        verified_calls: 5,
        valid_until: env.ledger().timestamp(),
        signature: BytesN::from_array(&env, &[0u8; 64]),
    };
    let before = settle_state(&ctx, lease_id);
    assert_eq!(
        ctx.registry
            .try_settle_lease_attested(&ctx.provider, &lease_id, &5, &unattested_attempt),
        Err(Ok(Error::AttestorNotConfigured))
    );
    assert_eq!(settle_state(&ctx, lease_id), before);
    assert!(env.events().all().events().is_empty());

    // Once the service has an attestor, plain settle_lease is refused.
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &attestor_key(&env, &ATTESTOR_A));
    let before = settle_state(&ctx, lease_id);
    assert_eq!(
        ctx.registry.try_settle_lease(&ctx.provider, &lease_id, &5),
        Err(Ok(Error::AttestationRequired))
    );
    assert_eq!(settle_state(&ctx, lease_id), before);
    assert!(env.events().all().events().is_empty());
}

#[test]
fn usage_delegate_is_revocable_and_cleared_on_transfer() {
    let env = Env::default();
    let (ctx, service) = setup_with_service(&env);
    let r = &ctx.registry;
    let id = r.create_lease(&ctx.consumer, &service, &5, &100);
    let delegate = Address::generate(&env);
    assert_eq!(r.get_usage_delegate(&id), None);
    for value in [Some(delegate.clone()), None, Some(delegate.clone())] {
        r.set_usage_delegate(&ctx.consumer, &id, &value);
        assert_authorized_only_by(&env, &ctx.consumer);
        assert_single_event(
            &env,
            &ctx.registry_id(),
            &crate::UsageDelegateChanged {
                schema_version: EVENT_SCHEMA_VERSION,
                lease_id: id,
                consumer: ctx.consumer.clone(),
                delegate: value.clone(),
            },
        );
        assert_eq!(r.get_usage_delegate(&id), value);
    }
    assert_eq!(
        r.try_set_usage_delegate(&delegate, &id, &None),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        r.try_transfer_lease(&delegate, &id, &delegate),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        r.try_request_early_cancel(&delegate, &id),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        r.try_settle_lease(&delegate, &id, &5),
        Err(Ok(Error::Unauthorized))
    );
    let owner = Address::generate(&env);
    r.transfer_lease(&ctx.consumer, &id, &owner);
    assert_eq!(r.get_usage_delegate(&id), None);
    assert_eq!(r.get_lease(&id).consumer, owner);
}

#[test]
fn usage_delegate_cannot_challenge_or_collect_refunds() {
    let env = Env::default();
    let (ctx, service) = setup_with_service(&env);
    let r = &ctx.registry;
    let delegate = Address::generate(&env);
    let a = r.create_lease(&ctx.consumer, &service, &5, &100);
    let b = r.create_lease(&ctx.consumer, &service, &5, &100);
    for id in [a, b] {
        r.set_usage_delegate(&ctx.consumer, &id, &Some(delegate.clone()));
    }
    env.ledger().set_timestamp(100);
    assert_eq!(r.get_usage_delegate(&a), None);
    r.settle_lease(&ctx.provider, &a, &2);
    assert_eq!(
        r.try_challenge_settlement(&delegate, &a, &endpoint_hash(&env)),
        Err(Ok(Error::Unauthorized))
    );
    env.ledger().set_timestamp(100 + GRACE);
    assert_eq!(
        r.try_revoke_expired_lease(&delegate, &b),
        Err(Ok(Error::Unauthorized))
    );
    r.revoke_expired_lease(&ctx.consumer, &b);
    assert_eq!(ctx.token.balance(&delegate), 0);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - 5 * RATE);
}

#[test]
fn refund_batch_validates_every_id_before_releasing_escrow() {
    let env = Env::default();
    let (ctx, service) = setup_with_service(&env);
    let r = &ctx.registry;
    let a = r.create_lease(&ctx.consumer, &service, &2, &100);
    let b = r.create_lease(&ctx.consumer, &service, &3, &101);
    let c = r.create_lease(&ctx.consumer, &service, &4, &100);
    r.transfer_lease(&ctx.consumer, &c, &ctx.admin);
    env.ledger().set_timestamp(100 + GRACE);
    for (ids, error) in [
        (Vec::new(&env), Error::InvalidBatchSize),
        (
            Vec::from_array(&env, [a; crate::MAX_REVOKE_BATCH as usize + 1]),
            Error::InvalidBatchSize,
        ),
        (Vec::from_array(&env, [a, a]), Error::DuplicateLeaseId),
        (Vec::from_array(&env, [a, b]), Error::RevokeWindowNotElapsed),
        (Vec::from_array(&env, [a, c]), Error::Unauthorized),
        (Vec::from_array(&env, [a, 999]), Error::LeaseNotFound),
    ] {
        assert_eq!(
            r.try_revoke_expired_leases(&ctx.consumer, &ids),
            Err(Ok(error))
        );
        assert_eq!(r.locked_balance(&a), 2 * RATE);
        assert_eq!(ctx.token.balance(&ctx.registry_id()), 9 * RATE);
    }
    env.ledger().set_timestamp(101 + GRACE);
    let ids = Vec::from_array(&env, [b, a]);
    r.revoke_expired_leases(&ctx.consumer, &ids);
    assert_authorized_only_by(&env, &ctx.consumer);
    let mut expected = Vec::new(&env);
    for (lease_id, refund) in [(b, 3 * RATE), (a, 2 * RATE)] {
        let event = LeaseRevoked {
            schema_version: EVENT_SCHEMA_VERSION,
            lease_id,
            consumer: ctx.consumer.clone(),
            refund,
        };
        expected.push_back((ctx.registry_id(), event.topics(&env), event.data(&env)));
    }
    assert_eq!(env.events().all(), expected);
    for id in ids.iter() {
        assert_eq!(r.lease_status(&id), LeaseStatus::Revoked);
        assert_eq!(r.locked_balance(&id), 0);
    }
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - 4 * RATE);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 4 * RATE);
    assert_eq!(
        r.try_revoke_expired_leases(&ctx.consumer, &ids),
        Err(Ok(Error::LeaseAlreadySettled))
    );
}

#[test]
fn challenge_index_tracks_open_cases_in_id_order() {
    let env = Env::default();
    let ctx = setup(&env);
    let r = &ctx.registry;
    let empty = r.get_challenged_leases(&0, &1);
    assert!(empty.done && empty.lease_ids.is_empty());
    let a = lease_with_proposed_settlement(&env, &ctx);
    let b = lease_with_proposed_settlement(&env, &ctx);
    for id in [b, a] {
        r.challenge_settlement(&ctx.consumer, &id, &endpoint_hash(&env));
    }
    let first = r.get_challenged_leases(&0, &1);
    assert_eq!(first.lease_ids, Vec::from_array(&env, [a]));
    assert!(!first.done);
    let last = r.get_challenged_leases(&first.next, &1);
    assert_eq!(last.lease_ids, Vec::from_array(&env, [b]));
    assert!(last.done);
    r.cancel_challenge(&ctx.consumer, &a);
    assert_eq!(r.get_challenged_leases(&0, &2).lease_ids, last.lease_ids);
    r.resolve_challenge(&ctx.admin, &b, &true);
    assert_eq!(r.get_challenged_leases(&0, &2), empty);
}

#[test]
fn challenge_index_skips_stale_candidates_across_bitmap_boundaries_without_rent() {
    let env = Env::default();
    let ctx = setup(&env);
    let id = lease_with_proposed_settlement(&env, &ctx);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &id, &endpoint_hash(&env));
    env.as_contract(&ctx.registry_id(), || {
        let mut record = storage::peek_settlement(&env, id).unwrap();
        storage::index_challenge(&env, 63, true);
        for other in [64, 4096, u64::MAX] {
            record.lease_id = other;
            storage::save_settlement(&env, &record);
            storage::index_challenge(&env, other, true);
        }
    });
    env.ledger()
        .set_sequence_number(env.ledger().sequence() + LEDGERS_PAST_BUMP_THRESHOLD);
    let ttl = |key| persistent_ttl(&env, &ctx.registry_id(), &key);
    let before = (ttl(DataKey::Challenges(0, 0)), ttl(DataKey::Settlement(id)));
    let page = ctx.registry.get_challenged_leases(&0, &2);
    assert_eq!(page.lease_ids, Vec::from_array(&env, [id]));
    assert_eq!(page.next, 63);
    assert!(!page.done);
    let last = ctx.registry.get_challenged_leases(&page.next, &3);
    assert_eq!(last.lease_ids, Vec::from_array(&env, [64, 4096, u64::MAX]));
    assert!(last.done);
    assert!(ctx.registry.get_challenged_leases(&last.next, &1).done);
    assert_eq!(
        before,
        (ttl(DataKey::Challenges(0, 0)), ttl(DataKey::Settlement(id)))
    );
}

#[test]
fn active_pages_advance_across_inactive_ranges_without_rent() {
    let env = Env::default();
    let (ctx, a) = setup_with_service(&env);
    let b = register_default_service(&env, &ctx);
    let c = register_default_service(&env, &ctx);
    let r = &ctx.registry;
    for id in [a, b] {
        r.set_service_active(&ctx.provider, &id, &false);
    }
    for limit in [0, MAX_PAGE_SIZE + 1] {
        assert_eq!(
            r.try_get_active_services(&0, &limit),
            Err(Ok(Error::InvalidLimit))
        );
        assert_eq!(
            r.try_get_challenged_leases(&0, &limit),
            Err(Ok(Error::InvalidLimit))
        );
    }
    env.ledger()
        .set_sequence_number(env.ledger().sequence() + LEDGERS_PAST_BUMP_THRESHOLD);
    let ttl = |id| persistent_ttl(&env, &ctx.registry_id(), &DataKey::Service(id));
    let before = (ttl(a), ttl(c));
    let first = r.get_active_services(&0, &2);
    assert!(first.services.is_empty() && !first.done);
    assert_eq!(first.next_start, c);
    let last = r.get_active_services(&first.next_start, &MAX_PAGE_SIZE);
    assert_eq!(last.services.len(), 1);
    assert_eq!(last.services.get(0).unwrap().service_id, c);
    assert!(last.done);
    assert_eq!(before, (ttl(a), ttl(c)));
    assert_eq!(r.get_services(&0, &3).services.len(), 3);
}

#[test]
fn refund_batch_accepts_the_full_limit() {
    let env = Env::default();
    let (ctx, service) = setup_with_service(&env);
    let mut ids = Vec::new(&env);
    for _ in 0..crate::MAX_REVOKE_BATCH {
        ids.push_back(ctx.registry.create_lease(&ctx.consumer, &service, &1, &100));
    }
    env.ledger().set_timestamp(100 + GRACE);
    ctx.registry.revoke_expired_leases(&ctx.consumer, &ids);
    assert_eq!(
        env.events().all().events().len(),
        crate::MAX_REVOKE_BATCH as usize
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn sparse_challenge_pages_resume_within_the_ledger_footprint() {
    let env = Env::default();
    let ctx = setup(&env);
    let id = lease_with_proposed_settlement(&env, &ctx);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &id, &endpoint_hash(&env));
    for n in 1..=15 {
        env.as_contract(&ctx.registry_id(), || {
            let mut record = storage::peek_settlement(&env, id).unwrap();
            record.lease_id = n << 60;
            storage::save_settlement(&env, &record);
            storage::index_challenge(&env, record.lease_id, true);
        });
    }
    let mut cursor = 0;
    let mut seen = std::vec::Vec::new();
    loop {
        let page = ctx.registry.get_challenged_leases(&cursor, &MAX_PAGE_SIZE);
        seen.extend(page.lease_ids.iter());
        if page.done {
            break;
        }
        assert!(page.next > cursor);
        cursor = page.next;
    }
    assert!(cursor > 0);
    assert_eq!(seen[0], id);
    assert_eq!(
        seen[1..],
        (1u64..=15).map(|n| n << 60).collect::<std::vec::Vec<_>>()
    );
}

// ---------------------------------------------------------------------------
// Preview views
// ---------------------------------------------------------------------------

#[test]
fn test_preview_settlement_matches_saved_proposal() {
    // Zero, partial and full calls, each previewed then settled for real:
    // the preview must equal the proposal `settle_lease` saves.
    for verified_calls in [0u32, 4, 10] {
        let env = Env::default();
        env.ledger().set_timestamp(1_000);
        let ctx = setup(&env);
        let service_id = register_default_service(&env, &ctx);
        let lease_id = ctx
            .registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);

        env.ledger().set_timestamp(4_601);
        let preview = ctx.registry.preview_settlement(&lease_id, &verified_calls);
        assert_eq!(preview.lease_id, lease_id);
        assert_eq!(preview.verified_calls, verified_calls);
        assert_eq!(preview.earned, RATE * verified_calls as i128);
        assert_eq!(preview.protocol_fee, 0);
        assert_eq!(preview.payout, preview.earned);
        assert_eq!(preview.refund, RATE * (10 - verified_calls) as i128);
        assert_eq!(preview.challengeable_until, 4_601 + CHALLENGE_WINDOW_SECS);
        // The preview proposed nothing.
        assert!(!ctx.registry.get_lease(&lease_id).settled);

        ctx.registry
            .settle_lease(&ctx.provider, &lease_id, &verified_calls);
        let settlement = ctx.registry.get_settlement(&lease_id);
        assert_eq!(settlement.verified_calls, preview.verified_calls);
        assert_eq!(settlement.payout, preview.payout);
        assert_eq!(settlement.refund, preview.refund);
        assert_eq!(settlement.challengeable_until, preview.challengeable_until);
    }
}

#[test]
fn test_preview_settlement_with_nonzero_fee_matches_saved_proposal() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let recipient = Address::generate(&env);
    // 2.5% of the 600 earned below is exactly 15, no rounding ambiguity.
    ctx.registry
        .set_protocol_fee(&ctx.admin, &250, &Some(recipient));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    env.ledger().set_timestamp(4_601);
    let preview = ctx.registry.preview_settlement(&lease_id, &6);
    assert_eq!(preview.earned, RATE * 6);
    assert_eq!(preview.protocol_fee, 15);
    assert_eq!(preview.payout, RATE * 6 - 15);
    assert_eq!(preview.refund, RATE * 4);

    ctx.registry.settle_lease(&ctx.provider, &lease_id, &6);
    let settlement = ctx.registry.get_settlement(&lease_id);
    assert_eq!(settlement.payout, preview.payout);
    assert_eq!(settlement.refund, preview.refund);
    assert_eq!(settlement.challengeable_until, preview.challengeable_until);
}

#[test]
fn test_preview_settlement_reports_the_same_errors_as_settle_lease() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    // Unknown lease, over-allotment calls, and not-yet-settleable all match.
    assert_eq!(
        ctx.registry.try_preview_settlement(&999, &0),
        Err(Ok(Error::LeaseNotFound))
    );
    assert_eq!(
        ctx.registry.try_preview_settlement(&lease_id, &11),
        Err(Ok(Error::InvalidCalls))
    );
    assert_eq!(
        ctx.registry.try_preview_settlement(&lease_id, &4),
        Err(Ok(Error::LeaseNotSettleable))
    );
    // A fully consumed lease previews fine before expiry, like settling it.
    assert!(ctx.registry.try_preview_settlement(&lease_id, &10).is_ok());

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &4);
    assert_eq!(
        ctx.registry.try_preview_settlement(&lease_id, &4),
        Err(Ok(Error::LeaseAlreadySettled))
    );
}

#[test]
fn test_preview_early_cancel_matches_lease_cancelled_amounts() {
    for verified_calls in [0u32, 4, 10] {
        let env = Env::default();
        env.ledger().set_timestamp(1_000);
        let ctx = setup(&env);
        let service_id = register_default_service(&env, &ctx);
        let lease_id = ctx
            .registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);

        // Previewable before any cancellation is requested: seeing the split
        // is what the request decision is based on.
        let preview = ctx
            .registry
            .preview_early_cancel(&lease_id, &verified_calls);
        assert_eq!(preview.lease_id, lease_id);
        assert_eq!(preview.verified_calls, verified_calls);
        assert_eq!(preview.payout, RATE * verified_calls as i128);
        assert_eq!(preview.refund, RATE * (10 - verified_calls) as i128);
        assert!(!ctx.registry.get_lease(&lease_id).settled);
        assert_eq!(ctx.token.balance(&ctx.registry_id()), RATE * 10);

        ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
        ctx.registry
            .approve_early_cancel(&ctx.provider, &lease_id, &verified_calls);
        assert_single_event(
            &env,
            &ctx.registry_id(),
            &LeaseCancelled {
                schema_version: EVENT_SCHEMA_VERSION,
                lease_id,
                provider: ctx.provider.clone(),
                consumer: ctx.consumer.clone(),
                verified_calls,
                payout: preview.payout,
                refund: preview.refund,
            },
        );
    }
}

#[test]
fn test_preview_early_cancel_reports_the_same_errors_as_approve() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert_eq!(
        ctx.registry.try_preview_early_cancel(&999, &0),
        Err(Ok(Error::LeaseNotFound))
    );
    assert_eq!(
        ctx.registry.try_preview_early_cancel(&lease_id, &11),
        Err(Ok(Error::InvalidCalls))
    );

    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &lease_id, &4);
    assert_eq!(
        ctx.registry.try_preview_early_cancel(&lease_id, &4),
        Err(Ok(Error::LeaseAlreadySettled))
    );
}

#[test]
fn test_preview_views_never_extend_ttl() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);

    for view in ["preview_settlement", "preview_early_cancel"] {
        let lease_id = ctx
            .registry
            .create_lease(&ctx.consumer, &service_id, &10, &3_600);
        let horizon = storage::lease_ttl_extend(&env, &ctx.registry.get_lease(&lease_id));
        advance_until_bump_is_due(&env, horizon);
        // Expire the lease so the settlement preview is settleable; the
        // ledger sequence jump above does not move the timestamp.
        env.ledger().set_timestamp(4_601);

        match view {
            "preview_settlement" => {
                ctx.registry.preview_settlement(&lease_id, &4);
            }
            _ => {
                ctx.registry.preview_early_cancel(&lease_id, &4);
            }
        }

        let (bumps, writes, rent) = last_invocation(&env);
        assert_eq!(bumps, 0, "{view} extended a storage TTL");
        assert_eq!(writes, 0, "{view} wrote the ledger");
        assert_eq!(rent, 0, "{view} charged the caller rent");
    }
}

// ---------------------------------------------------------------------------
// #211: attestation is bound to the registry contract id
// ---------------------------------------------------------------------------

/// A signature produced for registry A is rejected by registry B, even when B
/// uses the same attestor key and the lease id, service id, call count and
/// `valid_until` all match.
#[test]
fn test_attestation_for_one_registry_is_rejected_by_another() {
    let env = Env::default();
    let (ctx_a, service_a, lease_a) = attested_lease(&env, &ATTESTOR_A);
    let (ctx_b, service_b, lease_b) = attested_lease(&env, &ATTESTOR_A);
    assert_eq!((service_a, lease_a), (service_b, lease_b));
    assert_ne!(ctx_a.registry_id(), ctx_b.registry_id());
    let valid_until = env.ledger().timestamp() + 100;

    let for_a = signed_attestation(
        &env,
        &ctx_a.registry_id(),
        &ATTESTOR_A,
        lease_a,
        service_a,
        4,
        valid_until,
    );
    let before = settle_state(&ctx_b, lease_b);
    assert!(ctx_b
        .registry
        .try_settle_lease_attested(&ctx_b.provider, &lease_b, &4, &for_a)
        .is_err());
    assert_eq!(settle_state(&ctx_b, lease_b), before);

    // The same attestation is valid on the registry it was signed for.
    ctx_a
        .registry
        .settle_lease_attested(&ctx_a.provider, &lease_a, &4, &for_a);
    assert_eq!(ctx_a.registry.lease_status(&lease_a), LeaseStatus::Settled);
}

// ---------------------------------------------------------------------------
// #210: early cancellation on attested services
// ---------------------------------------------------------------------------

/// An attested service with a live, requested early cancellation.
fn attested_cancel_lease<'a>(env: &'a Env, seed: &[u8; 32]) -> (Ctx<'a>, u64, u64) {
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(env);
    ctx.registry
        .set_service_attestor(&ctx.provider, &service_id, &attestor_key(env, seed));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    env.ledger().set_timestamp(1_500);
    (ctx, service_id, lease_id)
}

#[test]
fn test_plain_early_cancel_approval_rejected_on_attested_service() {
    let env = Env::default();
    let (ctx, _service_id, lease_id) = attested_cancel_lease(&env, &ATTESTOR_A);
    let before = settle_state(&ctx, lease_id);
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &lease_id, &10),
        Err(Ok(Error::AttestationRequired))
    );
    assert_eq!(settle_state(&ctx, lease_id), before);
    assert_eq!(ctx.registry.total_locked(), RATE * 10);
}

#[test]
fn test_plain_early_cancel_approval_rejected_on_threshold_service() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let seeds = sorted_test_seeds();
    ctx.registry.set_service_attestors(
        &ctx.provider,
        &service_id,
        &Some(attestor_set_from_seeds(&env, &seeds[..3], 2)),
    );
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel(&ctx.provider, &lease_id, &3),
        Err(Ok(Error::AttestationRequired))
    );

    let valid_until = env.ledger().timestamp() + 100;
    let mut sigs = Vec::new(&env);
    for seed in &seeds[..2] {
        sigs.push_back(sign_usage_for_seed(
            &env,
            &ctx.registry_id(),
            seed,
            lease_id,
            service_id,
            3,
            valid_until,
        ));
    }
    let attestation = ThresholdUsageAttestation {
        lease_id,
        service_id,
        verified_calls: 3,
        valid_until,
        signatures: sigs,
    };
    ctx.registry
        .approve_early_cancel_threshold(&ctx.provider, &lease_id, &3, &attestation);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 3);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 3);
    assert_eq!(ctx.registry.total_locked(), 0);
}

#[test]
fn test_attested_early_cancel_with_valid_attestation() {
    let env = Env::default();
    let (ctx, service_id, lease_id) = attested_cancel_lease(&env, &ATTESTOR_A);
    let valid_until = env.ledger().timestamp() + 100;
    let attestation = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        4,
        valid_until,
    );
    ctx.registry
        .approve_early_cancel_attested(&ctx.provider, &lease_id, &4, &attestation);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
    assert_eq!(ctx.token.balance(&ctx.consumer), FUNDING - RATE * 4);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
    assert_eq!(ctx.registry.get_lease(&lease_id).used_calls, 4);
    assert_eq!(ctx.registry.total_locked(), 0);
}

#[test]
fn test_attested_early_cancel_rejects_invalid_attestations() {
    let env = Env::default();
    let (ctx, service_id, lease_id) = attested_cancel_lease(&env, &ATTESTOR_A);
    let valid_until = env.ledger().timestamp() + 100;
    let before = settle_state(&ctx, lease_id);

    // Signed by the wrong key.
    let wrong_key = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_B,
        lease_id,
        service_id,
        4,
        valid_until,
    );
    assert!(ctx
        .registry
        .try_approve_early_cancel_attested(&ctx.provider, &lease_id, &4, &wrong_key)
        .is_err());

    // Valid signature but for a different call count than claimed.
    let other_calls = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        2,
        valid_until,
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel_attested(&ctx.provider, &lease_id, &4, &other_calls),
        Err(Ok(Error::AttestationMismatch))
    );

    // Stale.
    let stale = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        4,
        env.ledger().timestamp() - 1,
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel_attested(&ctx.provider, &lease_id, &4, &stale),
        Err(Ok(Error::AttestationStale))
    );
    assert_eq!(settle_state(&ctx, lease_id), before);
}

#[test]
fn test_attested_early_cancel_on_unattested_service_is_rejected() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    let attestation = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        4,
        env.ledger().timestamp() + 100,
    );
    assert_eq!(
        ctx.registry
            .try_approve_early_cancel_attested(&ctx.provider, &lease_id, &4, &attestation),
        Err(Ok(Error::AttestorNotConfigured))
    );
    // The plain path is unchanged for a service with no attestor.
    ctx.registry
        .approve_early_cancel(&ctx.provider, &lease_id, &4);
    assert_eq!(ctx.token.balance(&ctx.provider), RATE * 4);
}

// ---------------------------------------------------------------------------
// #213 / #215: escrow total and cap
// ---------------------------------------------------------------------------

/// Sum of `locked_balance` over leases `1..=count`.
fn sum_live_locked(ctx: &Ctx) -> i128 {
    let mut sum = 0i128;
    for id in 1..=ctx.registry.lease_count() {
        sum += ctx.registry.locked_balance(&id);
    }
    sum
}

#[test]
fn test_total_locked_tracks_every_money_path() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    assert_eq!(ctx.registry.total_locked(), 0);
    assert_eq!(ctx.registry.get_escrow_cap(), (None, 0));

    // Five leases: early-cancelled, finalized, challenge upheld, challenge
    // rejected, revoked.
    let cancel = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let finalize = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &4, &3_600);
    let upheld = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &5, &3_600);
    let rejected = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &6, &3_600);
    let revoke = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &7, &3_600);
    assert_eq!(ctx.registry.total_locked(), RATE * 32);
    assert_eq!(ctx.registry.total_locked(), sum_live_locked(&ctx));
    assert_eq!(
        ctx.registry.total_locked(),
        ctx.token.balance(&ctx.registry_id())
    );

    ctx.registry.request_early_cancel(&ctx.consumer, &cancel);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &cancel, &3);
    assert_eq!(ctx.registry.total_locked(), RATE * 22);
    assert_eq!(ctx.registry.total_locked(), sum_live_locked(&ctx));

    // Settlement proposals leave funds in escrow.
    ctx.registry.settle_lease(&ctx.provider, &finalize, &4);
    env.ledger().set_timestamp(1_000 + 3_600);
    ctx.registry.settle_lease(&ctx.provider, &upheld, &2);
    ctx.registry.settle_lease(&ctx.provider, &rejected, &3);
    assert_eq!(ctx.registry.total_locked(), RATE * 22);
    assert_eq!(ctx.registry.total_locked(), sum_live_locked(&ctx));

    let evidence = BytesN::from_array(&env, &[9u8; 32]);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &upheld, &evidence);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &rejected, &evidence);
    ctx.registry.resolve_challenge(&ctx.admin, &upheld, &true);
    assert_eq!(ctx.registry.total_locked(), RATE * 17);
    ctx.registry
        .resolve_challenge(&ctx.admin, &rejected, &false);
    assert_eq!(ctx.registry.total_locked(), RATE * 11);

    env.ledger()
        .set_timestamp(1_000 + 3_600 + CHALLENGE_WINDOW_SECS + crate::SETTLE_GRACE_PERIOD_SECS);
    ctx.registry.finalize_settlement(&finalize);
    assert_eq!(ctx.registry.total_locked(), RATE * 7);
    assert_eq!(ctx.registry.total_locked(), sum_live_locked(&ctx));

    ctx.registry.revoke_expired_lease(&ctx.consumer, &revoke);
    assert_eq!(ctx.registry.total_locked(), 0);
    assert_eq!(sum_live_locked(&ctx), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_total_locked_counts_protocol_fee_on_finalize() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let recipient = Address::generate(&env);
    ctx.registry
        .set_protocol_fee(&ctx.admin, &1_000, &Some(recipient));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &10);
    env.ledger().set_timestamp(1_000 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&lease_id);
    assert_eq!(ctx.registry.total_locked(), 0);
    assert_eq!(ctx.token.balance(&ctx.registry_id()), 0);
}

#[test]
fn test_escrow_cap_blocks_leases_before_any_transfer() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);

    ctx.registry.set_escrow_cap(&ctx.admin, &Some(RATE * 10));
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &EscrowCapSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            cap: Some(RATE * 10),
        },
    );
    assert_eq!(ctx.registry.get_escrow_cap(), (Some(RATE * 10), 0));

    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &6, &3_600);
    let count = ctx.registry.lease_count();
    let consumer_before = ctx.token.balance(&ctx.consumer);
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &5, &3_600),
        Err(Ok(Error::EscrowCapExceeded))
    );
    let beneficiary = Address::generate(&env);
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&ctx.consumer, &beneficiary, &service_id, &5, &3_600),
        Err(Ok(Error::EscrowCapExceeded))
    );
    assert_eq!(ctx.registry.lease_count(), count);
    assert_eq!(ctx.token.balance(&ctx.consumer), consumer_before);

    // Exactly at the cap is allowed.
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &4, &3_600);
    assert_eq!(ctx.registry.get_escrow_cap(), (Some(RATE * 10), RATE * 10));

    // Released escrow frees room under the cap.
    ctx.registry.request_early_cancel(&ctx.consumer, &first);
    ctx.registry.approve_early_cancel(&ctx.provider, &first, &0);
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &6, &3_600);

    // Clearing the cap lifts the limit.
    ctx.registry.set_escrow_cap(&ctx.admin, &None);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &EscrowCapSet {
            schema_version: EVENT_SCHEMA_VERSION,
            admin: ctx.admin.clone(),
            cap: None,
        },
    );
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &50, &3_600);
    assert_eq!(ctx.registry.get_escrow_cap(), (None, RATE * 60));
}

#[test]
fn test_escrow_cap_validation_and_admin_only() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert_eq!(
        ctx.registry
            .try_set_escrow_cap(&ctx.provider, &Some(RATE * 100)),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry.try_set_escrow_cap(&ctx.admin, &Some(0)),
        Err(Ok(Error::InvalidEscrowCap))
    );
    assert_eq!(
        ctx.registry.try_set_escrow_cap(&ctx.admin, &Some(-1)),
        Err(Ok(Error::InvalidEscrowCap))
    );
    // The cap cannot be lowered below what is already locked.
    assert_eq!(
        ctx.registry
            .try_set_escrow_cap(&ctx.admin, &Some(RATE * 10 - 1)),
        Err(Ok(Error::InvalidEscrowCap))
    );
    ctx.registry.set_escrow_cap(&ctx.admin, &Some(RATE * 10));
    assert_eq!(ctx.registry.get_escrow_cap(), (Some(RATE * 10), RATE * 10));
}

// ---------------------------------------------------------------------------
// #205 update_service endpoint-hash validation
// ---------------------------------------------------------------------------

#[test]
fn test_update_service_rejects_all_zero_endpoint_hash() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let before = ctx.registry.get_service(&service_id);

    assert_eq!(
        ctx.registry.try_update_service(
            &ctx.provider,
            &service_id,
            &(RATE * 2),
            &BytesN::from_array(&env, &[0u8; 32]),
        ),
        Err(Ok(Error::InvalidEndpointHash))
    );
    assert_eq!(ctx.registry.get_service(&service_id), before);
    assert!(env.events().all().events().is_empty());
}

#[test]
fn test_update_service_accepts_a_single_nonzero_endpoint_hash_byte() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let mut raw = [0u8; 32];
    raw[17] = 1;
    let hash = BytesN::from_array(&env, &raw);

    ctx.registry
        .update_service(&ctx.provider, &service_id, &(RATE * 2), &hash);
    let service = ctx.registry.get_service(&service_id);
    assert_eq!(service.endpoint_hash, hash);
    assert_eq!(service.rate_per_call, RATE * 2);
}

// ---------------------------------------------------------------------------
// #216 pause/unpause idempotence
// ---------------------------------------------------------------------------

#[test]
fn test_pause_and_unpause_noops_emit_no_second_event() {
    let env = Env::default();
    let ctx = setup(&env);
    let impostor = Address::generate(&env);

    ctx.registry.pause(&ctx.admin);
    assert!(!env.events().all().events().is_empty());
    assert!(ctx.registry.is_paused());

    // A repeated pause succeeds without writing or emitting.
    ctx.registry.pause(&ctx.admin);
    assert!(env.events().all().events().is_empty());
    assert!(ctx.registry.is_paused());

    // Admin checks still run before the no-op return.
    assert_eq!(
        ctx.registry.try_pause(&impostor),
        Err(Ok(Error::Unauthorized))
    );

    ctx.registry.unpause(&ctx.admin);
    assert!(!env.events().all().events().is_empty());
    assert!(!ctx.registry.is_paused());

    // A repeated unpause succeeds without writing or emitting.
    ctx.registry.unpause(&ctx.admin);
    assert!(env.events().all().events().is_empty());
    assert!(!ctx.registry.is_paused());
    assert_eq!(
        ctx.registry.try_unpause(&impostor),
        Err(Ok(Error::Unauthorized))
    );
}

// ---------------------------------------------------------------------------
// #212 attestation valid_until horizon
// ---------------------------------------------------------------------------

#[test]
fn test_attestation_valid_until_horizon_boundary() {
    let env = Env::default();
    let (ctx, service_id, lease_id) = attested_lease(&env, &ATTESTOR_A);
    let now = env.ledger().timestamp();
    let calls = 4;

    let too_far = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        calls,
        now + MAX_ATTESTATION_VALIDITY_SECS + 1,
    );
    let before = settle_state(&ctx, lease_id);
    assert_eq!(
        ctx.registry
            .try_settle_lease_attested(&ctx.provider, &lease_id, &calls, &too_far),
        Err(Ok(Error::AttestationValidityTooLong))
    );
    assert!(env.events().all().events().is_empty());
    assert_eq!(settle_state(&ctx, lease_id), before);

    // Exactly at the horizon is accepted.
    let at_boundary = signed_attestation(
        &env,
        &ctx.registry_id(),
        &ATTESTOR_A,
        lease_id,
        service_id,
        calls,
        now + MAX_ATTESTATION_VALIDITY_SECS,
    );
    ctx.registry
        .settle_lease_attested(&ctx.provider, &lease_id, &calls, &at_boundary);
    assert!(ctx.registry.get_lease(&lease_id).settled);
}

#[test]
fn test_threshold_attestation_valid_until_horizon_boundary() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let seeds = sorted_test_seeds();
    let cfg = attestor_set_from_seeds(&env, &seeds[..3], 2);
    ctx.registry
        .set_service_attestors(&ctx.provider, &service_id, &Some(cfg.clone()));
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(1_000 + 3_600);
    let now = env.ledger().timestamp();

    let mut sigs = Vec::new(&env);
    sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[0],
        lease_id,
        service_id,
        4,
        now + MAX_ATTESTATION_VALIDITY_SECS + 1,
    ));
    sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[1],
        lease_id,
        service_id,
        4,
        now + MAX_ATTESTATION_VALIDITY_SECS + 1,
    ));
    let too_far = ThresholdUsageAttestation {
        lease_id,
        service_id,
        verified_calls: 4,
        valid_until: now + MAX_ATTESTATION_VALIDITY_SECS + 1,
        signatures: sigs,
    };
    assert_eq!(
        ctx.registry
            .try_settle_lease_threshold_attested(&ctx.provider, &lease_id, &4, &too_far,),
        Err(Ok(Error::AttestationValidityTooLong))
    );

    let mut at_boundary_sigs = Vec::new(&env);
    at_boundary_sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[0],
        lease_id,
        service_id,
        4,
        now + MAX_ATTESTATION_VALIDITY_SECS,
    ));
    at_boundary_sigs.push_back(sign_usage_for_seed(
        &env,
        &ctx.registry_id(),
        &seeds[1],
        lease_id,
        service_id,
        4,
        now + MAX_ATTESTATION_VALIDITY_SECS,
    ));
    let at_boundary = ThresholdUsageAttestation {
        lease_id,
        service_id,
        verified_calls: 4,
        valid_until: now + MAX_ATTESTATION_VALIDITY_SECS,
        signatures: at_boundary_sigs,
    };
    ctx.registry
        .settle_lease_threshold_attested(&ctx.provider, &lease_id, &4, &at_boundary);
    assert!(ctx.registry.get_lease(&lease_id).settled);
}

// ---------------------------------------------------------------------------
// #217 per-consumer open-lease cap
// ---------------------------------------------------------------------------

#[test]
fn test_open_lease_limit_defaults_set_clear_and_events() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let outsider = Address::generate(&env);

    assert_eq!(ctx.registry.get_service_open_lease_limit(&service_id), None);
    assert_eq!(
        ctx.registry
            .try_set_service_open_lease_limit(&outsider, &service_id, &Some(2)),
        Err(Ok(Error::Unauthorized))
    );
    assert_eq!(
        ctx.registry
            .try_set_service_open_lease_limit(&ctx.provider, &service_id, &Some(0)),
        Err(Ok(Error::InvalidOpenLeaseLimit))
    );

    ctx.registry
        .set_service_open_lease_limit(&ctx.provider, &service_id, &Some(2));
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceOpenLeaseLimitSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider: ctx.provider.clone(),
            max_open_leases: Some(2),
        },
    );
    assert_eq!(
        ctx.registry.get_service_open_lease_limit(&service_id),
        Some(2)
    );

    ctx.registry
        .set_service_open_lease_limit(&ctx.provider, &service_id, &None);
    assert_single_event(
        &env,
        &ctx.registry_id(),
        &ServiceOpenLeaseLimitSet {
            service_id,
            schema_version: EVENT_SCHEMA_VERSION,
            provider: ctx.provider.clone(),
            max_open_leases: None,
        },
    );
    assert_eq!(ctx.registry.get_service_open_lease_limit(&service_id), None);
}

#[test]
fn test_open_lease_limit_enforced_for_create_and_create_lease_for() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    let delegate = Address::generate(&env);
    ctx.registry
        .set_service_open_lease_limit(&ctx.provider, &service_id, &Some(2));

    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);
    ctx.registry
        .create_lease(&ctx.consumer, &service_id, &1, &3_600);

    let balance_before = ctx.token.balance(&ctx.consumer);
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &1, &3_600),
        Err(Ok(Error::OpenLeaseLimitExceeded))
    );
    assert_eq!(
        ctx.registry
            .try_create_lease_for(&delegate, &ctx.consumer, &service_id, &1, &3_600,),
        Err(Ok(Error::OpenLeaseLimitExceeded))
    );
    assert_eq!(ctx.token.balance(&ctx.consumer), balance_before);
    assert!(env.events().all().events().is_empty());

    // Another consumer is unaffected by this consumer's limit.
    let other = Address::generate(&env);
    ctx.token.mint(&other, &(RATE * 10));
    ctx.registry.create_lease(&other, &service_id, &1, &3_600);
}

#[test]
fn test_open_lease_limit_slot_freed_by_settle_cancel_revoke_and_resolve() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (ctx, service_id) = setup_with_service(&env);
    ctx.registry
        .set_service_open_lease_limit(&ctx.provider, &service_id, &Some(1));

    // Settling frees a slot.
    let settled = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &100);
    assert_eq!(
        ctx.registry
            .try_create_lease(&ctx.consumer, &service_id, &1, &100),
        Err(Ok(Error::OpenLeaseLimitExceeded))
    );
    ctx.registry.settle_lease(&ctx.provider, &settled, &1);
    let next = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &100);

    // Approving an early cancellation frees a slot.
    ctx.registry.request_early_cancel(&ctx.consumer, &next);
    ctx.registry.approve_early_cancel(&ctx.provider, &next, &0);
    let cancelled = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &100);

    // Revoking an expired lease frees a slot.
    env.ledger().set_timestamp(1_100 + GRACE + 1);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &cancelled);
    let resolved = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &100);

    // Challenging and resolving a settlement frees a slot.
    ctx.registry.settle_lease(&ctx.provider, &resolved, &1);
    ctx.registry
        .challenge_settlement(&ctx.consumer, &resolved, &endpoint_hash(&env));
    ctx.registry
        .resolve_challenge(&ctx.admin, &resolved, &false);
    let _after = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &1, &100);
}

#[test]
fn bump_leases_validates_bounds_duplicates_and_atomicity() {
    let env = Env::default();
    env.mock_all_auths();
    let (ctx, service_id) = setup_with_service(&env);
    let l1 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10u32, &600u64);
    let l2 = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10u32, &600u64);

    assert_eq!(
        ctx.registry.try_bump_leases(&Vec::new(&env)),
        Err(Ok(Error::InvalidBatchSize))
    );
    let mut oversized = Vec::new(&env);
    for _ in 0..21 {
        oversized.push_back(l1);
    }
    assert_eq!(
        ctx.registry.try_bump_leases(&oversized),
        Err(Ok(Error::InvalidBatchSize))
    );

    let mut dup = Vec::new(&env);
    dup.push_back(l1);
    dup.push_back(l1);
    assert_eq!(
        ctx.registry.try_bump_leases(&dup),
        Err(Ok(Error::DuplicateLeaseId))
    );

    let mut missing = Vec::new(&env);
    missing.push_back(l1);
    missing.push_back(9999u64);
    assert_eq!(
        ctx.registry.try_bump_leases(&missing),
        Err(Ok(Error::LeaseNotFound))
    );

    let mut valid = Vec::new(&env);
    valid.push_back(l1);
    valid.push_back(l2);
    ctx.registry.bump_leases(&valid);
}

#[test]
fn set_service_endpoint_and_rate_update_single_fields() {
    let env = Env::default();
    env.mock_all_auths();
    let (ctx, service_id) = setup_with_service(&env);
    let new_endpoint = BytesN::from_array(&env, &[9u8; 32]);
    ctx.registry
        .set_service_endpoint(&ctx.provider, &service_id, &new_endpoint);
    let svc = ctx.registry.get_service(&service_id);
    assert_eq!(svc.endpoint_hash, new_endpoint);

    ctx.registry
        .set_service_rate(&ctx.provider, &service_id, &250i128);
    let svc2 = ctx.registry.get_service(&service_id);
    assert_eq!(svc2.rate_per_call, 250i128);
}

// ---------------------------------------------------------------------------
// `get_cancel_request` (#223) and `lease_statuses` (#236)
// ---------------------------------------------------------------------------

#[test]
fn test_get_cancel_request_reports_the_pending_request() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    assert!(ctx.registry.get_cancel_request(&lease_id).is_none());

    env.ledger().set_timestamp(1_200);
    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);

    assert_eq!(
        ctx.registry.get_cancel_request(&lease_id),
        Some(crate::types::CancelRequest {
            lease_id,
            requested_at: 1_200,
        })
    );
}

#[test]
fn test_get_cancel_request_is_empty_after_withdraw_reject_and_approve() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let withdrawn = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let rejected = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let approved = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);

    for lease_id in [withdrawn, rejected, approved] {
        ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
        assert!(ctx.registry.get_cancel_request(&lease_id).is_some());
    }

    ctx.registry
        .withdraw_early_cancel(&ctx.consumer, &withdrawn);
    ctx.registry.reject_early_cancel(&ctx.provider, &rejected);
    ctx.registry
        .approve_early_cancel(&ctx.provider, &approved, &4);

    assert!(ctx.registry.get_cancel_request(&withdrawn).is_none());
    assert!(ctx.registry.get_cancel_request(&rejected).is_none());
    assert!(ctx.registry.get_cancel_request(&approved).is_none());
}

#[test]
fn test_get_cancel_request_rejects_an_unknown_lease() {
    let env = Env::default();
    let ctx = setup(&env);
    assert_eq!(
        ctx.registry.try_get_cancel_request(&999),
        Err(Ok(Error::LeaseNotFound))
    );
}

#[test]
fn test_get_cancel_request_does_not_extend_ttl() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    ctx.registry.request_early_cancel(&ctx.consumer, &lease_id);
    let registry_id = ctx.registry_id();

    env.ledger()
        .with_mut(|ledger| ledger.sequence_number += LEDGERS_PAST_BUMP_THRESHOLD);

    let request_key = DataKey::CancelRequest(lease_id);
    let lease_key = DataKey::Lease(lease_id);
    let request_before = persistent_ttl(&env, &registry_id, &request_key);
    let lease_before = persistent_ttl(&env, &registry_id, &lease_key);

    assert!(ctx.registry.get_cancel_request(&lease_id).is_some());

    assert_eq!(
        persistent_ttl(&env, &registry_id, &request_key),
        request_before
    );
    assert_eq!(persistent_ttl(&env, &registry_id, &lease_key), lease_before);
}

#[test]
fn test_lease_statuses_reports_status_remaining_calls_and_settlement_state() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let active = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &10_000);
    let proposed = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let expired = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let unknown = 9_999u64;

    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &proposed, &3);

    let ids = Vec::from_array(&env, [active, proposed, expired, unknown]);
    let entries = ctx.registry.lease_statuses(&ids);
    assert_eq!(entries.len(), 4);

    let entry = entries.get(0).unwrap();
    assert_eq!(entry.lease_id, active);
    assert_eq!(entry.status, Some(LeaseStatus::Active));
    assert_eq!(entry.remaining_calls, 10);
    assert!(entry.settlement_state.is_none());

    let entry = entries.get(1).unwrap();
    assert_eq!(entry.lease_id, proposed);
    assert_eq!(entry.status, Some(LeaseStatus::Settled));
    assert_eq!(entry.remaining_calls, 0);
    assert_eq!(entry.settlement_state, Some(SettlementState::Pending));

    let entry = entries.get(2).unwrap();
    assert_eq!(entry.lease_id, expired);
    assert_eq!(entry.status, Some(LeaseStatus::Expired));
    assert_eq!(entry.remaining_calls, 0);
    assert!(entry.settlement_state.is_none());

    // An unknown id is reported on its own and does not fail the batch.
    let entry = entries.get(3).unwrap();
    assert_eq!(entry.lease_id, unknown);
    assert!(entry.status.is_none());
    assert_eq!(entry.remaining_calls, 0);
    assert!(entry.settlement_state.is_none());
}

#[test]
fn test_lease_statuses_matches_the_individual_views() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let active = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &10_000);
    let proposed = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &proposed, &3);

    let ids = Vec::from_array(&env, [active, proposed]);
    let entries = ctx.registry.lease_statuses(&ids);
    for (index, lease_id) in [active, proposed].into_iter().enumerate() {
        let entry = entries.get(index as u32).unwrap();
        assert_eq!(entry.status, Some(ctx.registry.lease_status(&lease_id)));
        assert_eq!(
            entry.remaining_calls,
            ctx.registry.remaining_calls(&lease_id)
        );
    }
}

#[test]
fn test_lease_statuses_reports_a_finalized_settlement() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &3);
    env.ledger().set_timestamp(4_601 + CHALLENGE_WINDOW_SECS);
    ctx.registry.finalize_settlement(&lease_id);

    let entries = ctx
        .registry
        .lease_statuses(&Vec::from_array(&env, [lease_id]));
    let entry = entries.get(0).unwrap();
    assert_eq!(entry.status, Some(LeaseStatus::Settled));
    assert_eq!(entry.settlement_state, Some(SettlementState::Finalized));
}

#[test]
fn test_lease_statuses_reports_a_revoked_lease() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601 + GRACE);
    ctx.registry.revoke_expired_lease(&ctx.consumer, &lease_id);

    let entries = ctx
        .registry
        .lease_statuses(&Vec::from_array(&env, [lease_id]));
    let entry = entries.get(0).unwrap();
    assert_eq!(entry.status, Some(LeaseStatus::Revoked));
    assert_eq!(entry.remaining_calls, 0);
    assert!(entry.settlement_state.is_none());
}

#[test]
fn test_lease_statuses_keeps_request_order_and_repeated_ids() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let first = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    let second = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &5, &3_600);

    let ids = Vec::from_array(&env, [second, first, second]);
    let entries = ctx.registry.lease_statuses(&ids);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries.get(0).unwrap().lease_id, second);
    assert_eq!(entries.get(0).unwrap().remaining_calls, 5);
    assert_eq!(entries.get(1).unwrap().lease_id, first);
    assert_eq!(entries.get(1).unwrap().remaining_calls, 10);
    assert_eq!(entries.get(2).unwrap(), entries.get(0).unwrap());
}

#[test]
fn test_lease_statuses_rejects_empty_and_oversized_lists() {
    let env = Env::default();
    let ctx = setup(&env);

    let empty: Vec<u64> = Vec::new(&env);
    assert_eq!(
        ctx.registry.try_lease_statuses(&empty),
        Err(Ok(Error::InvalidLimit))
    );

    let mut ids: Vec<u64> = Vec::new(&env);
    for id in 1..=u64::from(MAX_PAGE_SIZE) {
        ids.push_back(id);
    }
    assert_eq!(ctx.registry.lease_statuses(&ids).len(), MAX_PAGE_SIZE);

    ids.push_back(u64::from(MAX_PAGE_SIZE) + 1);
    assert_eq!(
        ctx.registry.try_lease_statuses(&ids),
        Err(Ok(Error::InvalidLimit))
    );
}

#[test]
fn test_lease_statuses_does_not_extend_ttl() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let ctx = setup(&env);
    let service_id = register_default_service(&env, &ctx);
    let lease_id = ctx
        .registry
        .create_lease(&ctx.consumer, &service_id, &10, &3_600);
    env.ledger().set_timestamp(4_601);
    ctx.registry.settle_lease(&ctx.provider, &lease_id, &3);
    let registry_id = ctx.registry_id();

    env.ledger()
        .with_mut(|ledger| ledger.sequence_number += LEDGERS_PAST_BUMP_THRESHOLD);

    let lease_key = DataKey::Lease(lease_id);
    let settlement_key = DataKey::Settlement(lease_id);
    let lease_before = persistent_ttl(&env, &registry_id, &lease_key);
    let settlement_before = persistent_ttl(&env, &registry_id, &settlement_key);

    let entries = ctx
        .registry
        .lease_statuses(&Vec::from_array(&env, [lease_id]));
    assert_eq!(entries.len(), 1);

    assert_eq!(persistent_ttl(&env, &registry_id, &lease_key), lease_before);
    assert_eq!(
        persistent_ttl(&env, &registry_id, &settlement_key),
        settlement_before
    );
}
