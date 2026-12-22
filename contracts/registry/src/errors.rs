use soroban_sdk::contracterror;

/** Contract-level error codes returned by [`crate::KeyLeaseRegistry`].
 * Codes are stable and start at 1 (`0` is reserved by the host for success).
 * New codes must be appended; codes are part of the ABI.
 * The full mapping is pinned by `ERROR_ABI` in `test.rs`; extend it on append.
 */
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    /// `init` was called on an already-initialized registry.
    AlreadyInitialized = 1,
    /// The registry has not been initialized.
    NotInitialized = 2,
    /// The caller is not authorized for this operation.
    Unauthorized = 3,
    /// No service exists for the given `service_id`.
    ServiceNotFound = 4,
    /// The service is deactivated and cannot be leased.
    ServiceInactive = 5,
    /// No lease exists for the given `lease_id`.
    LeaseNotFound = 6,
    /// The lease has already been settled or revoked.
    LeaseAlreadySettled = 7,
    /// The lease cannot be settled yet: it has not expired and is not fully used.
    LeaseNotSettleable = 8,
    /// The lease has not reached its expiry timestamp.
    LeaseNotExpired = 9,
    /// The 24-hour post-expiry grace window for provider settlement has not elapsed.
    RevokeWindowNotElapsed = 10,
    /// Invalid call count (zero, or greater than the allocated allotment).
    InvalidCalls = 11,
    /// Invalid lease duration (must be greater than zero).
    InvalidDuration = 12,
    /// Invalid per-call rate (must be greater than zero).
    InvalidRate = 13,
    /// The escrow token address has not been configured.
    TokenNotSet = 14,
    /// Arithmetic overflow during rate or deposit math.
    Overflow = 15,
    /// Lease duration exceeds `MAX_LEASE_DURATION_SECS`, so its storage entry
    /// could not be kept alive for the whole term.
    DurationTooLong = 16,
    /// Deposit exceeds `MAX_LEASE_DEPOSIT`. Distinct from `Overflow`: the
    /// multiplication fit in `i128`, the amount is simply too large to escrow
    /// in a single lease.
    DepositTooLarge = 17,
    /// The service has no attestor configured, so `settle_lease_attested` is the
    /// wrong entry point for it. Plain `settle_lease` is.
    AttestorNotConfigured = 18,
    /// The service requires an attestation, and plain `settle_lease` or
    /// `approve_early_cancel` cannot supply one.
    AttestationRequired = 19,
    /// The attestation is for a different lease, service or call count than the
    /// settlement it is presented with.
    AttestationMismatch = 20,
    /// The attestation's `valid_until` has already passed.
    AttestationStale = 21,
    /// There is no pending upgrade to execute or cancel.
    NoPendingUpgrade = 22,
    /// The proposed upgrade is still inside its mandatory delay window.
    UpgradeDelayNotElapsed = 23,
    /// A page size outside `1..=MAX_PAGE_SIZE`, so serving it would read an
    /// unbounded number of ledger entries in one transaction.
    InvalidLimit = 24,
    /// No early-cancellation request exists for the lease.
    CancellationNotRequested = 25,
    /// The lease already has a pending early-cancellation request.
    CancellationAlreadyRequested = 26,
    /// Early cancellation is only available before the lease expires.
    LeaseExpired = 27,
    /// No settlement has been proposed for the given `lease_id`.
    SettlementNotFound = 28,
    /// The settlement has already been finalized; funds have been released.
    SettlementFinalized = 29,
    /// The consumer challenge window has closed (or was never open).
    ChallengeWindowClosed = 30,
    /// The settlement is already under an active consumer challenge.
    SettlementChallenged = 31,
    /// There is no active challenge to cancel or resolve.
    NoActiveChallenge = 32,
    /// The challenge window has not closed yet, so the payout stays locked.
    ChallengeWindowStillOpen = 33,
    /// The challenge evidence hash is all zeroes.
    InvalidEvidence = 34,
    /// The lease is already settled or revoked and cannot change hands.
    LeaseNotTransferable = 35,
    /// The transfer target is the current consumer.
    InvalidConsumer = 36,
    /// Published `rate_per_call` exceeds `MAX_RATE_PER_CALL`. Appended after the
    /// challenge-window and transfer codes so every number already published
    /// keeps its meaning.
    RateTooHigh = 37,
    /// Stored data predates the schema this Wasm was built for. The registry
    /// is stopped until the admin runs `migrate`.
    SchemaMigrationRequired = 38,
    /// Stored data was written by a newer schema than this Wasm understands
    /// (a downgrade), or no migration path exists. Roll the upgrade back.
    SchemaVersionUnsupported = 39,
    /// No admin transfer is pending, so there is nothing to accept or cancel.
    NoPendingAdminTransfer = 40,
    /// The pending admin transfer is past its `expires_at` and can no longer
    /// be accepted. The current admin must propose again.
    AdminTransferExpired = 41,
    /// The proposed admin is the current admin; a transfer must change hands.
    InvalidAdmin = 42,
    /// `register_service` or `update_service` was called with an all-zero
    /// `endpoint_hash`, which commits to nothing and is treated as a placeholder.
    /// Appended after the schema-versioning and admin-transfer codes so every
    /// number already published keeps its meaning.
    InvalidEndpointHash = 43,
    /// The contract is currently paused by admin emergency action. New
    /// service registrations and lease creations are refused; settlements and
    /// consumer revocations remain available.
    ContractPaused = 44,
    /// A token transfer did not debit and credit the requested amount exactly.
    InvalidTokenBehavior = 45,
    /// The configured protocol fee exceeds `MAX_PROTOCOL_FEE_BPS`.
    FeeTooHigh = 46,
    /// A non-zero protocol fee requires a configured recipient.
    FeeRecipientNotSet = 47,
    /// The registry itself cannot receive protocol fees.
    InvalidFeeRecipient = 48,
    /// Invalid threshold attestor configuration (empty set, exceeds
    /// `MAX_ATTESTOR_SET_SIZE`, `threshold == 0` or `> attestors.len()`, or
    /// duplicate key in set).
    InvalidAttestorConfig = 49,
    /// Fewer than `threshold` signatures were supplied for threshold attestation.
    InsufficientAttestations = 50,
    /// More than one signature from the same attestor key was supplied.
    DuplicateAttestorSignature = 51,
    /// A signature's signer public key is not in the service's attestor set.
    UnknownAttestor = 52,
    /// Signatures are not in strictly ascending lexicographical order by signer.
    InvalidAttestorOrder = 53,
    /// No ids supplied or batch exceeds its maximum allowed size.
    InvalidBatchSize = 54,
    /// A refund batch contains a repeated id.
    DuplicateLeaseId = 55,
    /// A service batch contains a repeated id.
    DuplicateServiceId = 56,
    /// Requested calls or duration exceeds the service's configured lease limits.
    ServiceLimitExceeded = 57,
    /// The single-key attestor public key is all zeroes, which cannot verify
    /// any Ed25519 signature and would block every attested settlement.
    InvalidAttestorKey = 58,
    /// `propose_upgrade` was called with an all-zero Wasm hash, which names no
    /// uploaded artifact and could only fail after the upgrade delay.
    InvalidWasmHash = 59,
    /// The registry contract's own address cannot be configured as the escrow
    /// token.
    InvalidToken = 60,
    /// The address passed to `set_token` did not answer the read-only SEP-41
    /// `balance` probe.
    InvalidTokenInterface = 61,
    /// No lease transfer proposal is pending for the lease.
    NoPendingLeaseTransfer = 62,
    /// The pending lease transfer is past its `expires_at` and can no longer
    /// be accepted. The current consumer must propose again.
    LeaseTransferExpired = 63,
    /// The provider retired the service, so it can no longer be used for new leases.
    ServiceRetired = 64,
    /// Creating the lease would push the total escrowed value above the
    /// admin-configured cap set with `set_escrow_cap`.
    EscrowCapExceeded = 65,
    /// `set_escrow_cap` was given a non-positive cap, or one below the value
    /// already locked in escrow.
    InvalidEscrowCap = 66,
    /// The escrow token cannot be changed while any lease is unsettled or a
    /// settlement remains pending.
    EscrowTokenLocked = 67,
    /// No protocol fee change is pending.
    NoPendingProtocolFee = 68,
    /// A pending protocol fee change cannot execute before its delay elapses.
    ProtocolFeeDelayNotElapsed = 69,
    /// The open-lease limit must be positive when set.
    InvalidOpenLeaseLimit = 70,
    /// The consumer already holds the configured open-lease limit.
    OpenLeaseLimitExceeded = 71,
    /// An attestation's validity window exceeds the maximum allowed duration.
    AttestationValidityTooLong = 72,
}
