use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use stellar_xdr::curr::{Limits, ReadXdr, ScAddress, ScMap, ScMapEntry, ScVal};

/// Latest event payload `schema_version` understood by this indexer.
pub const SUPPORTED_EVENT_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LeaseLifecycleStatus {
    #[default]
    Active,
    SettlementProposed,
    Challenged,
    Settled,
    Cancelled,
    Revoked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceRecord {
    pub service_id: u64,
    pub provider: String,
    pub rate_per_call: i128,
    pub endpoint_hash: String,
    pub is_active: bool,
    #[serde(default)]
    pub attestor: Option<String>,
    pub updated_ledger: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingUpgradeRecord {
    pub new_wasm_hash: String,
    pub execute_after: u64,
    pub proposed_ledger: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingAdminRecord {
    pub proposed_by: String,
    pub new_admin: String,
    pub expires_at: u64,
    pub proposed_ledger: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseRecord {
    pub lease_id: u64,
    pub service_id: u64,
    pub consumer: String,
    pub allocated_calls: u32,
    pub used_calls: u32,
    pub expires_at: u64,
    pub locked_deposit: i128,
    #[serde(default)]
    pub rate_per_call: Option<i128>,
    #[serde(default)]
    pub delegate: Option<String>,
    pub settled: bool,
    #[serde(default)]
    pub status: LeaseLifecycleStatus,
    pub provider: Option<String>,
    pub payout: Option<i128>,
    #[serde(default)]
    pub protocol_fee: Option<i128>,
    pub refund: Option<i128>,
    #[serde(default)]
    pub challengeable_until: Option<u64>,
    #[serde(default)]
    pub challenged: bool,
    #[serde(default)]
    pub challenge_evidence_hash: Option<String>,
    #[serde(default)]
    pub challenge_upheld: Option<bool>,
    #[serde(default)]
    pub cancellation_requested: bool,
    #[serde(default)]
    pub revoked: bool,
    pub created_ledger: u32,
    pub settled_ledger: Option<u32>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseLedger {
    pub leases: BTreeMap<u64, LeaseRecord>,
    #[serde(default)]
    pub services: BTreeMap<u64, ServiceRecord>,
    #[serde(default)]
    pub admin: Option<String>,
    #[serde(default)]
    pub pending_admin: Option<PendingAdminRecord>,
    #[serde(default)]
    pub escrow_token: Option<String>,
    #[serde(default)]
    pub protocol_fee_bps: Option<u32>,
    #[serde(default)]
    pub fee_recipient: Option<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub pending_upgrade: Option<PendingUpgradeRecord>,
    #[serde(default)]
    pub current_wasm_hash: Option<String>,
    #[serde(default)]
    pub storage_schema_version: Option<u32>,
    pub last_indexed_ledger: u32,
}

impl LeaseLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_or_create<P: AsRef<Path>>(path: P) -> std::io::Result<Self> {
        let path = path.as_ref();
        if path.exists() {
            let data = fs::read_to_string(path)?;
            serde_json::from_str(&data)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        } else {
            Ok(Self::new())
        }
    }

    pub fn save<P: AsRef<Path>>(&self, path: P) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut file = File::create(path)?;
        file.write_all(json.as_bytes())?;
        file.flush()?;
        Ok(())
    }

    pub fn advance_cursor(&mut self, ledger: u32) {
        if ledger > self.last_indexed_ledger {
            self.last_indexed_ledger = ledger;
        }
    }

    pub fn resolve_start_ledger(&self, explicit_start: Option<u32>) -> u32 {
        match explicit_start {
            Some(start) => start,
            None if self.last_indexed_ledger > 0 => self.last_indexed_ledger.saturating_add(1),
            None => 0,
        }
    }

    fn ensure_lease_entry(&mut self, lease_id: u64, ledger: u32) -> &mut LeaseRecord {
        self.leases.entry(lease_id).or_insert_with(|| LeaseRecord {
            lease_id,
            service_id: 0,
            consumer: String::from("unknown"),
            allocated_calls: 0,
            used_calls: 0,
            expires_at: 0,
            locked_deposit: 0,
            rate_per_call: None,
            delegate: None,
            settled: false,
            status: LeaseLifecycleStatus::Active,
            provider: None,
            payout: None,
            protocol_fee: None,
            refund: None,
            challengeable_until: None,
            challenged: false,
            challenge_evidence_hash: None,
            challenge_upheld: None,
            cancellation_requested: false,
            revoked: false,
            created_ledger: ledger,
            settled_ledger: None,
        })
    }

    pub fn apply_event(&mut self, event: &ParsedEvent, ledger: u32) {
        if ledger > self.last_indexed_ledger {
            self.last_indexed_ledger = ledger;
        }

        match event {
            ParsedEvent::RegistryInitialized { admin, .. } => {
                self.admin = Some(admin.clone());
                self.paused = false;
                println!("[REGISTRY_INITIALIZED] admin={admin}");
            }
            ParsedEvent::EscrowTokenSet { admin, token, .. } => {
                self.admin = Some(admin.clone());
                self.escrow_token = Some(token.clone());
                println!("[ESCROW_TOKEN_SET] admin={admin} token={token}");
            }
            ParsedEvent::ProtocolFeeSet {
                admin,
                fee_bps,
                fee_recipient,
                ..
            } => {
                self.admin = Some(admin.clone());
                self.protocol_fee_bps = Some(*fee_bps);
                self.fee_recipient = fee_recipient.clone();
                println!(
                    "[PROTOCOL_FEE_SET] admin={admin} fee_bps={fee_bps} recipient={}",
                    fee_recipient.as_deref().unwrap_or("none")
                );
            }
            ParsedEvent::ServiceRegistered {
                service_id,
                provider,
                rate_per_call,
                endpoint_hash,
                ..
            } => {
                let record = ServiceRecord {
                    service_id: *service_id,
                    provider: provider.clone(),
                    rate_per_call: *rate_per_call,
                    endpoint_hash: endpoint_hash.clone(),
                    is_active: true,
                    attestor: None,
                    updated_ledger: ledger,
                };
                println!(
                    "[SERVICE_REGISTERED] Service #{service_id}: provider={provider} rate={rate_per_call} endpoint_hash={endpoint_hash}"
                );
                self.services.insert(*service_id, record);
            }
            ParsedEvent::ServiceStatusChanged {
                service_id,
                provider,
                is_active,
                ..
            } => {
                let entry = self
                    .services
                    .entry(*service_id)
                    .or_insert_with(|| ServiceRecord {
                        service_id: *service_id,
                        provider: provider.clone(),
                        rate_per_call: 0,
                        endpoint_hash: String::new(),
                        is_active: *is_active,
                        attestor: None,
                        updated_ledger: ledger,
                    });
                entry.is_active = *is_active;
                entry.updated_ledger = ledger;
                println!(
                    "[SERVICE_STATUS_CHANGED] Service #{service_id}: provider={provider} is_active={is_active}"
                );
            }
            ParsedEvent::ServiceRateUpdated {
                service_id,
                provider,
                rate_per_call,
                endpoint_hash,
                ..
            } => {
                let entry = self
                    .services
                    .entry(*service_id)
                    .or_insert_with(|| ServiceRecord {
                        service_id: *service_id,
                        provider: provider.clone(),
                        rate_per_call: *rate_per_call,
                        endpoint_hash: endpoint_hash.clone(),
                        is_active: true,
                        attestor: None,
                        updated_ledger: ledger,
                    });
                entry.rate_per_call = *rate_per_call;
                entry.endpoint_hash = endpoint_hash.clone();
                entry.updated_ledger = ledger;
                println!(
                    "[SERVICE_RATE_UPDATED] Service #{service_id}: provider={provider} rate={rate_per_call} endpoint_hash={endpoint_hash}"
                );
            }
            ParsedEvent::ServiceAttestorSet {
                service_id,
                provider,
                attestor,
                ..
            } => {
                let entry = self
                    .services
                    .entry(*service_id)
                    .or_insert_with(|| ServiceRecord {
                        service_id: *service_id,
                        provider: provider.clone(),
                        rate_per_call: 0,
                        endpoint_hash: String::new(),
                        is_active: true,
                        attestor: None,
                        updated_ledger: ledger,
                    });
                entry.attestor = attestor.clone();
                entry.updated_ledger = ledger;
                println!(
                    "[SERVICE_ATTESTOR_SET] Service #{service_id}: provider={provider} attestor={}",
                    attestor.as_deref().unwrap_or("none")
                );
            }
            ParsedEvent::LeaseCreated {
                lease_id,
                service_id,
                consumer,
                allocated_calls,
                expires_at,
                locked_deposit,
                rate_per_call,
                ..
            } => {
                let existing_delegate = self
                    .leases
                    .get(lease_id)
                    .and_then(|existing| existing.delegate.clone());
                let record = LeaseRecord {
                    lease_id: *lease_id,
                    service_id: *service_id,
                    consumer: consumer.clone(),
                    allocated_calls: *allocated_calls,
                    used_calls: 0,
                    expires_at: *expires_at,
                    locked_deposit: *locked_deposit,
                    rate_per_call: *rate_per_call,
                    delegate: existing_delegate,
                    settled: false,
                    status: LeaseLifecycleStatus::Active,
                    provider: None,
                    payout: None,
                    protocol_fee: None,
                    refund: None,
                    challengeable_until: None,
                    challenged: false,
                    challenge_evidence_hash: None,
                    challenge_upheld: None,
                    cancellation_requested: false,
                    revoked: false,
                    created_ledger: ledger,
                    settled_ledger: None,
                };
                println!(
                    "[LEASE_CREATED] Lease #{}: service={} consumer={} calls={} deposit={} stroops expires_at={}",
                    record.lease_id,
                    record.service_id,
                    record.consumer,
                    record.allocated_calls,
                    record.locked_deposit,
                    record.expires_at
                );
                self.leases.insert(*lease_id, record);
            }
            ParsedEvent::LeaseDelegated {
                lease_id,
                delegate,
                consumer,
                ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.delegate = Some(delegate.clone());
                entry.consumer = consumer.clone();
                println!(
                    "[LEASE_DELEGATED] Lease #{lease_id}: delegate={delegate} consumer={consumer}"
                );
            }
            ParsedEvent::LeaseTransferred {
                lease_id, from, to, ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.consumer = to.clone();
                entry.cancellation_requested = false;
                println!("[LEASE_TRANSFERRED] Lease #{lease_id}: from={from} to={to}");
            }
            ParsedEvent::LeaseSettlementProposed {
                lease_id,
                provider,
                verified_calls,
                payout,
                refund,
                challengeable_until,
                ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.status = LeaseLifecycleStatus::SettlementProposed;
                entry.provider = Some(provider.clone());
                entry.used_calls = *verified_calls;
                entry.payout = Some(*payout);
                entry.refund = Some(*refund);
                entry.challengeable_until = Some(*challengeable_until);
                println!(
                    "[LEASE_SETTLEMENT_PROPOSED] Lease #{lease_id}: provider={provider} verified_calls={verified_calls} payout={payout} refund={refund} challengeable_until={challengeable_until}"
                );
            }
            ParsedEvent::LeaseChallenged {
                lease_id,
                consumer,
                evidence_hash,
                ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.status = LeaseLifecycleStatus::Challenged;
                entry.challenged = true;
                entry.challenge_evidence_hash = Some(evidence_hash.clone());
                println!(
                    "[LEASE_CHALLENGED] Lease #{lease_id}: consumer={consumer} evidence_hash={evidence_hash}"
                );
            }
            ParsedEvent::LeaseChallengeCancelled {
                lease_id, consumer, ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.status = LeaseLifecycleStatus::SettlementProposed;
                entry.challenged = false;
                entry.challenge_evidence_hash = None;
                println!("[LEASE_CHALLENGE_CANCELLED] Lease #{lease_id}: consumer={consumer}");
            }
            ParsedEvent::LeaseChallengeResolved {
                lease_id,
                admin,
                upheld,
                ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.challenged = false;
                entry.challenge_upheld = Some(*upheld);
                println!(
                    "[LEASE_CHALLENGE_RESOLVED] Lease #{lease_id}: admin={admin} upheld={upheld}"
                );
            }
            ParsedEvent::LeaseCancellationRequested {
                lease_id, consumer, ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.cancellation_requested = true;
                println!("[LEASE_CANCELLATION_REQUESTED] Lease #{lease_id}: consumer={consumer}");
            }
            ParsedEvent::LeaseCancellationRejected {
                lease_id, provider, ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.cancellation_requested = false;
                println!("[LEASE_CANCELLATION_REJECTED] Lease #{lease_id}: provider={provider}");
            }
            ParsedEvent::LeaseCancellationWithdrawn {
                lease_id, consumer, ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                entry.cancellation_requested = false;
                println!("[LEASE_CANCELLATION_WITHDRAWN] Lease #{lease_id}: consumer={consumer}");
            }
            ParsedEvent::LeaseCancelled {
                lease_id,
                provider,
                consumer,
                verified_calls,
                payout,
                refund,
                ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                if entry.locked_deposit == 0 {
                    entry.locked_deposit = *payout + *refund;
                }
                entry.settled = true;
                entry.status = LeaseLifecycleStatus::Cancelled;
                entry.cancellation_requested = false;
                entry.consumer = consumer.clone();
                entry.provider = Some(provider.clone());
                entry.used_calls = *verified_calls;
                entry.payout = Some(*payout);
                entry.refund = Some(*refund);
                entry.settled_ledger = Some(ledger);
                println!(
                    "[LEASE_CANCELLED] Lease #{lease_id}: provider={provider} consumer={consumer} verified_calls={verified_calls} payout={payout} refund={refund}"
                );
            }
            ParsedEvent::LeaseSettled {
                lease_id,
                provider,
                verified_calls,
                payout,
                protocol_fee,
                refund,
                ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                if entry.locked_deposit == 0 {
                    entry.locked_deposit = *payout + *protocol_fee + *refund;
                }
                if entry.allocated_calls == 0 {
                    entry.allocated_calls = *verified_calls;
                }
                entry.settled = true;
                entry.status = LeaseLifecycleStatus::Settled;
                entry.challenged = false;
                entry.used_calls = *verified_calls;
                entry.provider = Some(provider.clone());
                entry.payout = Some(*payout);
                entry.protocol_fee = Some(*protocol_fee);
                entry.refund = Some(*refund);
                entry.settled_ledger = Some(ledger);

                println!(
                    "[LEASE_SETTLED] Lease #{}: provider={} verified_calls={} payout={} stroops fee={} stroops refund={} stroops (consumer={})",
                    entry.lease_id,
                    provider,
                    verified_calls,
                    payout,
                    protocol_fee,
                    refund,
                    entry.consumer
                );
            }
            ParsedEvent::LeaseRevoked {
                lease_id,
                consumer,
                refund,
                ..
            } => {
                let entry = self.ensure_lease_entry(*lease_id, ledger);
                if entry.locked_deposit == 0 {
                    entry.locked_deposit = *refund;
                }
                entry.settled = true;
                entry.revoked = true;
                entry.status = LeaseLifecycleStatus::Revoked;
                entry.consumer = consumer.clone();
                entry.used_calls = 0;
                entry.payout = Some(0);
                entry.refund = Some(*refund);
                entry.settled_ledger = Some(ledger);
                println!("[LEASE_REVOKED] Lease #{lease_id}: consumer={consumer} refund={refund}");
            }
            ParsedEvent::SchemaMigrated {
                admin,
                from_version,
                to_version,
                ..
            } => {
                self.admin = Some(admin.clone());
                self.storage_schema_version = Some(*to_version);
                println!("[SCHEMA_MIGRATED] admin={admin} from={from_version} to={to_version}");
            }
            ParsedEvent::UpgradeProposed {
                admin,
                new_wasm_hash,
                execute_after,
                ..
            } => {
                self.admin = Some(admin.clone());
                self.pending_upgrade = Some(PendingUpgradeRecord {
                    new_wasm_hash: new_wasm_hash.clone(),
                    execute_after: *execute_after,
                    proposed_ledger: ledger,
                });
                println!(
                    "[UPGRADE_PROPOSED] admin={admin} wasm={new_wasm_hash} execute_after={execute_after}"
                );
            }
            ParsedEvent::UpgradeCancelled {
                admin,
                new_wasm_hash,
                ..
            } => {
                self.admin = Some(admin.clone());
                self.pending_upgrade = None;
                println!("[UPGRADE_CANCELLED] admin={admin} wasm={new_wasm_hash}");
            }
            ParsedEvent::ContractUpgraded {
                admin,
                new_wasm_hash,
                execute_after,
                ..
            } => {
                self.admin = Some(admin.clone());
                self.pending_upgrade = None;
                self.current_wasm_hash = Some(new_wasm_hash.clone());
                println!(
                    "[CONTRACT_UPGRADED] admin={admin} wasm={new_wasm_hash} execute_after={execute_after}"
                );
            }
            ParsedEvent::AdminTransferProposed {
                admin,
                new_admin,
                expires_at,
                ..
            } => {
                self.admin = Some(admin.clone());
                self.pending_admin = Some(PendingAdminRecord {
                    proposed_by: admin.clone(),
                    new_admin: new_admin.clone(),
                    expires_at: *expires_at,
                    proposed_ledger: ledger,
                });
                println!(
                    "[ADMIN_TRANSFER_PROPOSED] admin={admin} new_admin={new_admin} expires_at={expires_at}"
                );
            }
            ParsedEvent::AdminTransferCanceled {
                admin, new_admin, ..
            } => {
                self.admin = Some(admin.clone());
                self.pending_admin = None;
                println!("[ADMIN_TRANSFER_CANCELED] admin={admin} new_admin={new_admin}");
            }
            ParsedEvent::AdminTransferAccepted {
                previous_admin,
                new_admin,
                ..
            } => {
                self.admin = Some(new_admin.clone());
                self.pending_admin = None;
                println!(
                    "[ADMIN_TRANSFER_ACCEPTED] previous_admin={previous_admin} new_admin={new_admin}"
                );
            }
            ParsedEvent::EmergencyPaused { admin, .. } => {
                self.admin = Some(admin.clone());
                self.paused = true;
                println!("[EMERGENCY_PAUSED] admin={admin}");
            }
            ParsedEvent::EmergencyUnpaused { admin, .. } => {
                self.admin = Some(admin.clone());
                self.paused = false;
                println!("[EMERGENCY_UNPAUSED] admin={admin}");
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedEvent {
    RegistryInitialized {
        schema_version: u32,
        admin: String,
    },
    EscrowTokenSet {
        schema_version: u32,
        admin: String,
        token: String,
    },
    ProtocolFeeSet {
        schema_version: u32,
        admin: String,
        fee_bps: u32,
        fee_recipient: Option<String>,
    },
    ServiceRegistered {
        service_id: u64,
        schema_version: u32,
        provider: String,
        rate_per_call: i128,
        endpoint_hash: String,
    },
    ServiceStatusChanged {
        service_id: u64,
        schema_version: u32,
        provider: String,
        is_active: bool,
    },
    ServiceRateUpdated {
        service_id: u64,
        schema_version: u32,
        provider: String,
        rate_per_call: i128,
        endpoint_hash: String,
    },
    ServiceAttestorSet {
        service_id: u64,
        schema_version: u32,
        provider: String,
        attestor: Option<String>,
    },
    LeaseCreated {
        lease_id: u64,
        schema_version: u32,
        service_id: u64,
        consumer: String,
        allocated_calls: u32,
        expires_at: u64,
        locked_deposit: i128,
        rate_per_call: Option<i128>,
    },
    LeaseSettlementProposed {
        schema_version: u32,
        lease_id: u64,
        provider: String,
        verified_calls: u32,
        payout: i128,
        refund: i128,
        challengeable_until: u64,
    },
    LeaseChallenged {
        schema_version: u32,
        lease_id: u64,
        consumer: String,
        evidence_hash: String,
    },
    LeaseChallengeCancelled {
        schema_version: u32,
        lease_id: u64,
        consumer: String,
    },
    LeaseChallengeResolved {
        schema_version: u32,
        lease_id: u64,
        admin: String,
        upheld: bool,
    },
    LeaseDelegated {
        lease_id: u64,
        schema_version: u32,
        delegate: String,
        consumer: String,
    },
    LeaseCancellationRequested {
        schema_version: u32,
        lease_id: u64,
        consumer: String,
    },
    LeaseCancellationRejected {
        schema_version: u32,
        lease_id: u64,
        provider: String,
    },
    LeaseCancellationWithdrawn {
        schema_version: u32,
        lease_id: u64,
        consumer: String,
    },
    LeaseCancelled {
        schema_version: u32,
        lease_id: u64,
        provider: String,
        consumer: String,
        verified_calls: u32,
        payout: i128,
        refund: i128,
    },
    LeaseTransferred {
        schema_version: u32,
        lease_id: u64,
        from: String,
        to: String,
    },
    LeaseSettled {
        lease_id: u64,
        schema_version: u32,
        provider: String,
        verified_calls: u32,
        payout: i128,
        protocol_fee: i128,
        refund: i128,
    },
    LeaseRevoked {
        lease_id: u64,
        schema_version: u32,
        consumer: String,
        refund: i128,
    },
    SchemaMigrated {
        schema_version: u32,
        admin: String,
        from_version: u32,
        to_version: u32,
    },
    UpgradeProposed {
        schema_version: u32,
        admin: String,
        new_wasm_hash: String,
        execute_after: u64,
    },
    UpgradeCancelled {
        schema_version: u32,
        admin: String,
        new_wasm_hash: String,
    },
    ContractUpgraded {
        schema_version: u32,
        admin: String,
        new_wasm_hash: String,
        execute_after: u64,
    },
    AdminTransferProposed {
        schema_version: u32,
        admin: String,
        new_admin: String,
        expires_at: u64,
    },
    AdminTransferCanceled {
        schema_version: u32,
        admin: String,
        new_admin: String,
    },
    AdminTransferAccepted {
        schema_version: u32,
        previous_admin: String,
        new_admin: String,
    },
    EmergencyPaused {
        schema_version: u32,
        admin: String,
    },
    EmergencyUnpaused {
        schema_version: u32,
        admin: String,
    },
}

#[derive(Debug, Deserialize)]
pub struct RawRpcEvent {
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub event_type: Option<String>,
    pub ledger: Option<u32>,
    #[serde(rename = "ledgerClosedAt")]
    pub ledger_closed_at: Option<String>,
    #[serde(rename = "contractId")]
    pub contract_id: Option<String>,
    pub topic: Vec<String>,
    pub value: serde_json::Value,
}

pub fn parse_scval_symbol(val: &ScVal) -> Option<String> {
    match val {
        ScVal::Symbol(sym) => Some(sym.to_string()),
        _ => None,
    }
}

pub fn parse_scval_u64(val: &ScVal) -> Option<u64> {
    match val {
        ScVal::U64(v) => Some(*v),
        _ => None,
    }
}

pub fn parse_scval_u32(val: &ScVal) -> Option<u32> {
    match val {
        ScVal::U32(v) => Some(*v),
        _ => None,
    }
}

pub fn parse_scval_bool(val: &ScVal) -> Option<bool> {
    match val {
        ScVal::Bool(v) => Some(*v),
        _ => None,
    }
}

pub fn parse_scval_i128(val: &ScVal) -> Option<i128> {
    match val {
        ScVal::I128(parts) => {
            let hi = parts.hi as i128;
            let lo = parts.lo as u128;
            Some((hi << 64) | (lo as i128))
        }
        _ => None,
    }
}

pub fn parse_scval_bytes_hex(val: &ScVal) -> Option<String> {
    match val {
        ScVal::Bytes(bytes) => Some(
            bytes
                .as_slice()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        ),
        _ => None,
    }
}

pub fn parse_scval_address(val: &ScVal) -> Option<String> {
    match val {
        ScVal::Address(addr) => match addr {
            ScAddress::Account(account_id) => {
                let stellar_xdr::curr::AccountId(
                    stellar_xdr::curr::PublicKey::PublicKeyTypeEd25519(stellar_xdr::curr::Uint256(
                        bytes,
                    )),
                ) = account_id;
                Some(
                    stellar_strkey::ed25519::PublicKey(*bytes)
                        .to_string()
                        .as_str()
                        .to_string(),
                )
            }
            ScAddress::Contract(contract_hash) => Some(
                stellar_strkey::Contract(contract_hash.0.clone().into())
                    .to_string()
                    .as_str()
                    .to_string(),
            ),
            _ => None,
        },
        _ => None,
    }
}

fn get_map_entry<'a>(entries: &'a [ScMapEntry], key: &str) -> Option<&'a ScVal> {
    for entry in entries {
        if let ScVal::Symbol(ref sym) = entry.key {
            if sym.to_string() == key {
                return Some(&entry.val);
            }
        }
    }
    None
}

fn parse_optional<T>(
    entries: &[ScMapEntry],
    key: &str,
    parser: fn(&ScVal) -> Option<T>,
) -> Option<Option<T>> {
    match get_map_entry(entries, key) {
        None | Some(ScVal::Void) => Some(None),
        Some(val) => parser(val).map(Some),
    }
}

fn parse_topic_u64(raw: &RawRpcEvent, index: usize) -> Option<u64> {
    let encoded = raw.topic.get(index)?;
    let val = ScVal::from_xdr_base64(encoded, Limits::none()).ok()?;
    parse_scval_u64(&val)
}

pub fn parse_event(raw: &RawRpcEvent) -> Option<ParsedEvent> {
    let topic0 = ScVal::from_xdr_base64(raw.topic.first()?, Limits::none()).ok()?;
    let event_name = parse_scval_symbol(&topic0)?;

    let value_val = match &raw.value {
        serde_json::Value::String(b64) => ScVal::from_xdr_base64(b64, Limits::none()).ok()?,
        _ => return None,
    };

    let entries = match value_val {
        ScVal::Map(Some(ScMap(entries))) => entries,
        _ => return None,
    };

    let schema_version = match get_map_entry(&entries, "schema_version") {
        Some(val) => parse_scval_u32(val)?,
        None => 0,
    };
    if schema_version > SUPPORTED_EVENT_SCHEMA_VERSION {
        return None;
    }

    match event_name.as_str() {
        "registry_initialized" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            Some(ParsedEvent::RegistryInitialized {
                schema_version,
                admin,
            })
        }
        "escrow_token_set" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let token = parse_scval_address(get_map_entry(&entries, "token")?)?;
            Some(ParsedEvent::EscrowTokenSet {
                schema_version,
                admin,
                token,
            })
        }
        "protocol_fee_set" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let fee_bps = parse_scval_u32(get_map_entry(&entries, "fee_bps")?)?;
            let fee_recipient = parse_optional(&entries, "fee_recipient", parse_scval_address)?;
            Some(ParsedEvent::ProtocolFeeSet {
                schema_version,
                admin,
                fee_bps,
                fee_recipient,
            })
        }
        "service_registered" => {
            let service_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let rate_per_call = parse_scval_i128(get_map_entry(&entries, "rate_per_call")?)?;
            let endpoint_hash = parse_scval_bytes_hex(get_map_entry(&entries, "endpoint_hash")?)?;
            Some(ParsedEvent::ServiceRegistered {
                service_id,
                schema_version,
                provider,
                rate_per_call,
                endpoint_hash,
            })
        }
        "service_status_changed" => {
            let service_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let is_active = parse_scval_bool(get_map_entry(&entries, "is_active")?)?;
            Some(ParsedEvent::ServiceStatusChanged {
                service_id,
                schema_version,
                provider,
                is_active,
            })
        }
        "service_rate_updated" => {
            let service_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let rate_per_call = parse_scval_i128(get_map_entry(&entries, "rate_per_call")?)?;
            let endpoint_hash = parse_scval_bytes_hex(get_map_entry(&entries, "endpoint_hash")?)?;
            Some(ParsedEvent::ServiceRateUpdated {
                service_id,
                schema_version,
                provider,
                rate_per_call,
                endpoint_hash,
            })
        }
        "service_attestor_set" => {
            let service_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let attestor = parse_optional(&entries, "attestor", parse_scval_bytes_hex)?;
            Some(ParsedEvent::ServiceAttestorSet {
                service_id,
                schema_version,
                provider,
                attestor,
            })
        }
        "lease_created" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let service_id = parse_scval_u64(get_map_entry(&entries, "service_id")?)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            let allocated_calls = parse_scval_u32(get_map_entry(&entries, "allocated_calls")?)?;
            let expires_at = parse_scval_u64(get_map_entry(&entries, "expires_at")?)?;
            let locked_deposit = parse_scval_i128(get_map_entry(&entries, "locked_deposit")?)?;
            let rate_per_call = parse_optional(&entries, "rate_per_call", parse_scval_i128)?;

            Some(ParsedEvent::LeaseCreated {
                lease_id,
                schema_version,
                service_id,
                consumer,
                allocated_calls,
                expires_at,
                locked_deposit,
                rate_per_call,
            })
        }
        "lease_settlement_proposed" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let verified_calls = parse_scval_u32(get_map_entry(&entries, "verified_calls")?)?;
            let payout = parse_scval_i128(get_map_entry(&entries, "payout")?)?;
            let refund = parse_scval_i128(get_map_entry(&entries, "refund")?)?;
            let challengeable_until =
                parse_scval_u64(get_map_entry(&entries, "challengeable_until")?)?;
            Some(ParsedEvent::LeaseSettlementProposed {
                schema_version,
                lease_id,
                provider,
                verified_calls,
                payout,
                refund,
                challengeable_until,
            })
        }
        "lease_challenged" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            let evidence_hash = parse_scval_bytes_hex(get_map_entry(&entries, "evidence_hash")?)?;
            Some(ParsedEvent::LeaseChallenged {
                schema_version,
                lease_id,
                consumer,
                evidence_hash,
            })
        }
        "lease_challenge_cancelled" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            Some(ParsedEvent::LeaseChallengeCancelled {
                schema_version,
                lease_id,
                consumer,
            })
        }
        "lease_challenge_resolved" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let upheld = parse_scval_bool(get_map_entry(&entries, "upheld")?)?;
            Some(ParsedEvent::LeaseChallengeResolved {
                schema_version,
                lease_id,
                admin,
                upheld,
            })
        }
        "lease_delegated" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let delegate = parse_scval_address(get_map_entry(&entries, "delegate")?)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            Some(ParsedEvent::LeaseDelegated {
                lease_id,
                schema_version,
                delegate,
                consumer,
            })
        }
        "lease_cancellation_requested" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            Some(ParsedEvent::LeaseCancellationRequested {
                schema_version,
                lease_id,
                consumer,
            })
        }
        "lease_cancellation_rejected" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            Some(ParsedEvent::LeaseCancellationRejected {
                schema_version,
                lease_id,
                provider,
            })
        }
        "lease_cancellation_withdrawn" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            Some(ParsedEvent::LeaseCancellationWithdrawn {
                schema_version,
                lease_id,
                consumer,
            })
        }
        "lease_cancelled" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            let verified_calls = parse_scval_u32(get_map_entry(&entries, "verified_calls")?)?;
            let payout = parse_scval_i128(get_map_entry(&entries, "payout")?)?;
            let refund = parse_scval_i128(get_map_entry(&entries, "refund")?)?;
            Some(ParsedEvent::LeaseCancelled {
                schema_version,
                lease_id,
                provider,
                consumer,
                verified_calls,
                payout,
                refund,
            })
        }
        "lease_transferred" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let from = parse_scval_address(get_map_entry(&entries, "from")?)?;
            let to = parse_scval_address(get_map_entry(&entries, "to")?)?;
            Some(ParsedEvent::LeaseTransferred {
                schema_version,
                lease_id,
                from,
                to,
            })
        }
        "lease_settled" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let verified_calls = parse_scval_u32(get_map_entry(&entries, "verified_calls")?)?;
            let payout = parse_scval_i128(get_map_entry(&entries, "payout")?)?;
            let protocol_fee =
                parse_optional(&entries, "protocol_fee", parse_scval_i128)?.unwrap_or(0);
            let refund = parse_scval_i128(get_map_entry(&entries, "refund")?)?;

            Some(ParsedEvent::LeaseSettled {
                lease_id,
                schema_version,
                provider,
                verified_calls,
                payout,
                protocol_fee,
                refund,
            })
        }
        "lease_revoked" => {
            let lease_id = parse_topic_u64(raw, 1)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            let refund = parse_scval_i128(get_map_entry(&entries, "refund")?)?;
            Some(ParsedEvent::LeaseRevoked {
                lease_id,
                schema_version,
                consumer,
                refund,
            })
        }
        "schema_migrated" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let from_version = parse_scval_u32(get_map_entry(&entries, "from_version")?)?;
            let to_version = parse_scval_u32(get_map_entry(&entries, "to_version")?)?;
            Some(ParsedEvent::SchemaMigrated {
                schema_version,
                admin,
                from_version,
                to_version,
            })
        }
        "upgrade_proposed" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let new_wasm_hash = parse_scval_bytes_hex(get_map_entry(&entries, "new_wasm_hash")?)?;
            let execute_after = parse_scval_u64(get_map_entry(&entries, "execute_after")?)?;
            Some(ParsedEvent::UpgradeProposed {
                schema_version,
                admin,
                new_wasm_hash,
                execute_after,
            })
        }
        "upgrade_cancelled" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let new_wasm_hash = parse_scval_bytes_hex(get_map_entry(&entries, "new_wasm_hash")?)?;
            Some(ParsedEvent::UpgradeCancelled {
                schema_version,
                admin,
                new_wasm_hash,
            })
        }
        "contract_upgraded" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let new_wasm_hash = parse_scval_bytes_hex(get_map_entry(&entries, "new_wasm_hash")?)?;
            let execute_after =
                parse_optional(&entries, "execute_after", parse_scval_u64)?.unwrap_or(0);
            Some(ParsedEvent::ContractUpgraded {
                schema_version,
                admin,
                new_wasm_hash,
                execute_after,
            })
        }
        "admin_transfer_proposed" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let new_admin = parse_scval_address(get_map_entry(&entries, "new_admin")?)?;
            let expires_at = parse_scval_u64(get_map_entry(&entries, "expires_at")?)?;
            Some(ParsedEvent::AdminTransferProposed {
                schema_version,
                admin,
                new_admin,
                expires_at,
            })
        }
        "admin_transfer_canceled" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            let new_admin = parse_scval_address(get_map_entry(&entries, "new_admin")?)?;
            Some(ParsedEvent::AdminTransferCanceled {
                schema_version,
                admin,
                new_admin,
            })
        }
        "admin_transfer_accepted" => {
            let previous_admin = parse_scval_address(get_map_entry(&entries, "previous_admin")?)?;
            let new_admin = parse_scval_address(get_map_entry(&entries, "new_admin")?)?;
            Some(ParsedEvent::AdminTransferAccepted {
                schema_version,
                previous_admin,
                new_admin,
            })
        }
        "emergency_paused" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            Some(ParsedEvent::EmergencyPaused {
                schema_version,
                admin,
            })
        }
        "emergency_unpaused" => {
            let admin = parse_scval_address(get_map_entry(&entries, "admin")?)?;
            Some(ParsedEvent::EmergencyUnpaused {
                schema_version,
                admin,
            })
        }
        _ => None,
    }
}

fn print_usage() {
    eprintln!(
        r#"KeyLease Event Indexer

USAGE:
    keylease-indexer [OPTIONS]

OPTIONS:
    --rpc-url <URL>           Soroban RPC URL [default: https://soroban-testnet.stellar.org]
    --contract-id <ID>        KeyLeaseRegistry contract ID on Stellar
    --start-ledger <N>        Starting ledger sequence number (overrides saved cursor)
    --ledger-file <PATH>      File path to persist the lease ledger [default: lease_ledger.json]
    --fixture <FILE>          Read events from a local JSON fixture file (offline mode)
    --reset                   Ignore any existing checkpoint file and start from scratch
    --once                    Poll once and exit instead of continuous loop
    --poll-interval <SECS>    Interval in seconds between RPC polls [default: 5]
    -h, --help                Print this help information
"#
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut rpc_url = std::env::var("KEYLEASE_RPC_URL")
        .unwrap_or_else(|_| "https://soroban-testnet.stellar.org".to_string());
    let mut contract_id = std::env::var("KEYLEASE_CONTRACT_ID")
        .unwrap_or_else(|_| "CCEZYHUJUICXVPLH6UC2OFZL2RG23QQ7EMZOWE32WVQPT25DCTIAFH62".to_string());
    let mut ledger_file =
        std::env::var("KEYLEASE_LEDGER_PATH").unwrap_or_else(|_| "lease_ledger.json".to_string());
    let mut explicit_start_ledger: Option<u32> = None;
    let mut fixture_file: Option<PathBuf> = None;
    let mut reset_state = false;
    let mut once = false;
    let mut poll_interval_secs: u64 = 5;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--rpc-url" if i + 1 < args.len() => {
                rpc_url = args[i + 1].clone();
                i += 2;
            }
            "--contract-id" if i + 1 < args.len() => {
                contract_id = args[i + 1].clone();
                i += 2;
            }
            "--start-ledger" if i + 1 < args.len() => {
                let val: u32 = args[i + 1].parse().unwrap_or_else(|e| {
                    eprintln!("Invalid --start-ledger '{}': {e}", args[i + 1]);
                    std::process::exit(1);
                });
                explicit_start_ledger = Some(val);
                i += 2;
            }
            "--ledger-file" if i + 1 < args.len() => {
                ledger_file = args[i + 1].clone();
                i += 2;
            }
            "--fixture" if i + 1 < args.len() => {
                fixture_file = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--reset" => {
                reset_state = true;
                i += 1;
            }
            "--once" => {
                once = true;
                i += 1;
            }
            "--poll-interval" if i + 1 < args.len() => {
                poll_interval_secs = args[i + 1].parse().unwrap_or_else(|e| {
                    eprintln!("Invalid --poll-interval '{}': {e}", args[i + 1]);
                    std::process::exit(1);
                });
                i += 2;
            }
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other => {
                eprintln!("Unknown argument: {other}");
                print_usage();
                std::process::exit(1);
            }
        }
    }

    let mut ledger = if reset_state {
        println!("Resetting indexer state for {ledger_file}");
        LeaseLedger::new()
    } else {
        match LeaseLedger::load_or_create(&ledger_file) {
            Ok(loaded) => loaded,
            Err(e) => {
                eprintln!("Failed to load checkpoint: {e}");
                std::process::exit(1);
            }
        }
    };

    let start_ledger = ledger.resolve_start_ledger(explicit_start_ledger);

    if let Some(fixture) = fixture_file {
        println!("Reading events from fixture: {}", fixture.display());
        let content = fs::read_to_string(&fixture)?;
        let events: Vec<RawRpcEvent> = serde_json::from_str(&content)?;
        for event in events {
            let seq = event.ledger.unwrap_or(0);
            if let Some(parsed) = parse_event(&event) {
                ledger.apply_event(&parsed, seq);
            } else {
                ledger.advance_cursor(seq);
            }
        }
        ledger.save(&ledger_file)?;
        println!(
            "Indexed {} leases and {} services into {}",
            ledger.leases.len(),
            ledger.services.len(),
            ledger_file
        );
        return Ok(());
    }

    println!("Starting KeyLease event indexer (read-only mode, no secret keys required)");
    println!("RPC URL:      {rpc_url}");
    println!("Contract ID:  {contract_id}");
    if explicit_start_ledger.is_none() && ledger.last_indexed_ledger > 0 {
        println!(
            "Resume cursor: ledger {} (last indexed: {})",
            start_ledger, ledger.last_indexed_ledger
        );
    } else {
        println!("Start ledger: {start_ledger}");
    }
    println!("Ledger store: {ledger_file}");

    let mut current_ledger = start_ledger;

    loop {
        let request_payload = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getEvents",
            "params": {
                "startLedger": current_ledger,
                "filters": [
                    {
                        "type": "contract",
                        "contractIds": [contract_id]
                    }
                ],
                "limit": 100
            }
        });

        match ureq::post(&rpc_url).send_json(&request_payload) {
            Ok(response) => {
                let resp_val: serde_json::Value = response.into_json()?;
                if let Some(events_arr) = resp_val["result"]["events"].as_array() {
                    for ev in events_arr {
                        if let Ok(raw_ev) = serde_json::from_value::<RawRpcEvent>(ev.clone()) {
                            let seq = raw_ev.ledger.unwrap_or(current_ledger);
                            if let Some(parsed) = parse_event(&raw_ev) {
                                ledger.apply_event(&parsed, seq);
                            } else {
                                ledger.advance_cursor(seq);
                            }
                            if seq >= current_ledger {
                                current_ledger = seq + 1;
                            }
                        }
                    }
                }
                if let Some(latest) = resp_val["result"]["latestLedger"].as_u64() {
                    let latest = latest as u32;
                    ledger.advance_cursor(latest);
                    if current_ledger <= latest {
                        current_ledger = latest + 1;
                    }
                }
                ledger.save(&ledger_file)?;
            }
            Err(e) => {
                eprintln!("[WARN] RPC request failed: {e}; will retry");
            }
        }

        if once {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(poll_interval_secs));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stellar_xdr::curr::{
        AccountId, ContractId, Hash, Int128Parts, PublicKey, ScBytes, ScSymbol, Uint256, WriteXdr,
    };

    fn account_val(seed: u8) -> ScVal {
        ScVal::Address(ScAddress::Account(AccountId(
            PublicKey::PublicKeyTypeEd25519(Uint256([seed; 32])),
        )))
    }

    fn contract_val(seed: u8) -> ScVal {
        ScVal::Address(ScAddress::Contract(ContractId(Hash([seed; 32]))))
    }

    fn bytes32_val(byte: u8) -> ScVal {
        ScVal::Bytes(ScBytes(vec![byte; 32].try_into().unwrap()))
    }

    fn symbol_xdr(name: &str) -> String {
        ScVal::Symbol(ScSymbol(name.try_into().unwrap()))
            .to_xdr_base64(Limits::none())
            .unwrap()
    }

    fn u64_xdr(v: u64) -> String {
        ScVal::U64(v).to_xdr_base64(Limits::none()).unwrap()
    }

    fn map_xdr(entries: Vec<(&str, ScVal)>) -> String {
        let map_entries: Vec<ScMapEntry> = entries
            .into_iter()
            .map(|(k, v)| ScMapEntry {
                key: ScVal::Symbol(ScSymbol(k.try_into().unwrap())),
                val: v,
            })
            .collect();
        ScVal::Map(Some(ScMap(map_entries.try_into().unwrap())))
            .to_xdr_base64(Limits::none())
            .unwrap()
    }

    fn raw_event(ledger: u32, topic: Vec<String>, value_xdr: String) -> RawRpcEvent {
        RawRpcEvent {
            id: Some(format!("{ledger:016}")),
            event_type: Some("contract".into()),
            ledger: Some(ledger),
            ledger_closed_at: Some("2026-01-01T00:00:00Z".into()),
            contract_id: Some("CCEZYHUJUICXVPLH6UC2OFZL2RG23QQ7EMZOWE32WVQPT25DCTIAFH62".into()),
            topic,
            value: serde_json::Value::String(value_xdr),
        }
    }

    #[test]
    fn test_parse_lease_created_and_settled_fixtures() {
        let raw_created = raw_event(
            100,
            vec![symbol_xdr("lease_created"), u64_xdr(42)],
            create_lease_created_val_xdr(),
        );

        let parsed = parse_event(&raw_created).expect("Should parse lease_created");
        match parsed {
            ParsedEvent::LeaseCreated {
                lease_id,
                schema_version,
                service_id,
                consumer,
                allocated_calls,
                expires_at,
                locked_deposit,
                rate_per_call,
            } => {
                assert_eq!(lease_id, 42);
                assert_eq!(schema_version, 0);
                assert_eq!(service_id, 1);
                assert!(!consumer.is_empty());
                assert_eq!(allocated_calls, 10);
                assert_eq!(expires_at, 5000);
                assert_eq!(locked_deposit, 1000);
                assert_eq!(rate_per_call, None);
            }
            _ => panic!("Expected LeaseCreated variant"),
        }

        let raw_settled = raw_event(
            120,
            vec![symbol_xdr("lease_settled"), u64_xdr(42)],
            create_lease_settled_val_xdr(),
        );

        let parsed = parse_event(&raw_settled).expect("Should parse lease_settled");
        match parsed {
            ParsedEvent::LeaseSettled {
                lease_id,
                schema_version,
                provider,
                verified_calls,
                payout,
                protocol_fee,
                refund,
            } => {
                assert_eq!(lease_id, 42);
                assert_eq!(schema_version, 0);
                assert!(!provider.is_empty());
                assert_eq!(verified_calls, 6);
                assert_eq!(payout, 600);
                assert_eq!(protocol_fee, 0);
                assert_eq!(refund, 400);
            }
            _ => panic!("Expected LeaseSettled variant"),
        }
    }

    #[test]
    fn test_unrelated_event_filtered() {
        let raw_other = raw_event(
            100,
            vec![symbol_xdr("other_event"), u64_xdr(42)],
            ScVal::Void.to_xdr_base64(Limits::none()).unwrap(),
        );

        assert!(parse_event(&raw_other).is_none());
    }

    #[test]
    fn test_malformed_or_missing_fields_rejected() {
        // Less than 2 topics for a lease event
        let raw_short_topic = raw_event(
            100,
            vec![symbol_xdr("lease_created")],
            create_lease_created_val_xdr(),
        );
        assert!(parse_event(&raw_short_topic).is_none());

        // Value is not a map
        let raw_invalid_val = raw_event(
            100,
            vec![symbol_xdr("lease_created"), u64_xdr(1)],
            ScVal::U32(123).to_xdr_base64(Limits::none()).unwrap(),
        );
        assert!(parse_event(&raw_invalid_val).is_none());

        // Unsupported future schema version
        let raw_future_schema = raw_event(
            100,
            vec![symbol_xdr("emergency_paused")],
            map_xdr(vec![
                ("admin", account_val(1)),
                ("schema_version", ScVal::U32(99)),
            ]),
        );
        assert!(parse_event(&raw_future_schema).is_none());
    }

    #[test]
    fn test_parse_all_contract_lifecycle_events_and_projection() {
        let admin1 = account_val(1);
        let admin2 = account_val(2);
        let provider = account_val(3);
        let consumer1 = account_val(4);
        let consumer2 = account_val(5);
        let delegate = account_val(6);
        let token = contract_val(7);
        let fee_recipient = account_val(8);

        let admin2_str = parse_scval_address(&admin2).unwrap();
        let provider_str = parse_scval_address(&provider).unwrap();
        let consumer1_str = parse_scval_address(&consumer1).unwrap();
        let consumer2_str = parse_scval_address(&consumer2).unwrap();
        let delegate_str = parse_scval_address(&delegate).unwrap();
        let token_str = parse_scval_address(&token).unwrap();
        let fee_recipient_str = parse_scval_address(&fee_recipient).unwrap();

        let fixtures: Vec<RawRpcEvent> = vec![
            // Admin & configuration
            raw_event(
                10,
                vec![symbol_xdr("registry_initialized")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                11,
                vec![symbol_xdr("escrow_token_set")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("schema_version", ScVal::U32(1)),
                    ("token", token.clone()),
                ]),
            ),
            raw_event(
                12,
                vec![symbol_xdr("protocol_fee_set")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("fee_bps", ScVal::U32(250)),
                    ("fee_recipient", fee_recipient.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            // Pause / unpause
            raw_event(
                13,
                vec![symbol_xdr("emergency_paused")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                14,
                vec![symbol_xdr("emergency_unpaused")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            // Upgrade flow
            raw_event(
                15,
                vec![symbol_xdr("upgrade_proposed")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("execute_after", ScVal::U64(99_999)),
                    ("new_wasm_hash", bytes32_val(0xaa)),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                16,
                vec![symbol_xdr("upgrade_cancelled")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("new_wasm_hash", bytes32_val(0xaa)),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                17,
                vec![symbol_xdr("contract_upgraded")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("execute_after", ScVal::U64(100_000)),
                    ("new_wasm_hash", bytes32_val(0xbb)),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                18,
                vec![symbol_xdr("schema_migrated")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("from_version", ScVal::U32(1)),
                    ("schema_version", ScVal::U32(1)),
                    ("to_version", ScVal::U32(2)),
                ]),
            ),
            // Admin transfer flow
            raw_event(
                19,
                vec![symbol_xdr("admin_transfer_proposed")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("expires_at", ScVal::U64(200_000)),
                    ("new_admin", admin2.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                20,
                vec![symbol_xdr("admin_transfer_canceled")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("new_admin", admin2.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                21,
                vec![symbol_xdr("admin_transfer_proposed")],
                map_xdr(vec![
                    ("admin", admin1.clone()),
                    ("expires_at", ScVal::U64(200_000)),
                    ("new_admin", admin2.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                22,
                vec![symbol_xdr("admin_transfer_accepted")],
                map_xdr(vec![
                    ("new_admin", admin2.clone()),
                    ("previous_admin", admin1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            // Service lifecycle + attestor
            raw_event(
                23,
                vec![symbol_xdr("service_registered"), u64_xdr(1)],
                map_xdr(vec![
                    ("endpoint_hash", bytes32_val(0x11)),
                    ("provider", provider.clone()),
                    ("rate_per_call", ScVal::I128(Int128Parts { hi: 0, lo: 100 })),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                24,
                vec![symbol_xdr("service_rate_updated"), u64_xdr(1)],
                map_xdr(vec![
                    ("endpoint_hash", bytes32_val(0x22)),
                    ("provider", provider.clone()),
                    ("rate_per_call", ScVal::I128(Int128Parts { hi: 0, lo: 150 })),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                25,
                vec![symbol_xdr("service_attestor_set"), u64_xdr(1)],
                map_xdr(vec![
                    ("attestor", bytes32_val(0x33)),
                    ("provider", provider.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                26,
                vec![symbol_xdr("service_status_changed"), u64_xdr(1)],
                map_xdr(vec![
                    ("is_active", ScVal::Bool(false)),
                    ("provider", provider.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            // Lease 1: delegated -> transferred -> settlement proposed -> challenged -> challenge cancelled -> settled
            raw_event(
                27,
                vec![symbol_xdr("lease_created"), u64_xdr(1)],
                map_xdr(vec![
                    ("allocated_calls", ScVal::U32(10)),
                    ("consumer", consumer1.clone()),
                    ("expires_at", ScVal::U64(5_000)),
                    (
                        "locked_deposit",
                        ScVal::I128(Int128Parts { hi: 0, lo: 1500 }),
                    ),
                    ("rate_per_call", ScVal::I128(Int128Parts { hi: 0, lo: 150 })),
                    ("schema_version", ScVal::U32(1)),
                    ("service_id", ScVal::U64(1)),
                ]),
            ),
            raw_event(
                28,
                vec![symbol_xdr("lease_delegated"), u64_xdr(1)],
                map_xdr(vec![
                    ("consumer", consumer1.clone()),
                    ("delegate", delegate.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                29,
                vec![symbol_xdr("lease_transferred"), u64_xdr(1)],
                map_xdr(vec![
                    ("from", consumer1.clone()),
                    ("schema_version", ScVal::U32(1)),
                    ("to", consumer2.clone()),
                ]),
            ),
            raw_event(
                30,
                vec![symbol_xdr("lease_settlement_proposed"), u64_xdr(1)],
                map_xdr(vec![
                    ("challengeable_until", ScVal::U64(91_400)),
                    ("payout", ScVal::I128(Int128Parts { hi: 0, lo: 878 })),
                    ("provider", provider.clone()),
                    ("refund", ScVal::I128(Int128Parts { hi: 0, lo: 600 })),
                    ("schema_version", ScVal::U32(1)),
                    ("verified_calls", ScVal::U32(6)),
                ]),
            ),
            raw_event(
                31,
                vec![symbol_xdr("lease_challenged"), u64_xdr(1)],
                map_xdr(vec![
                    ("consumer", consumer2.clone()),
                    ("evidence_hash", bytes32_val(0x44)),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                32,
                vec![symbol_xdr("lease_challenge_cancelled"), u64_xdr(1)],
                map_xdr(vec![
                    ("consumer", consumer2.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                33,
                vec![symbol_xdr("lease_challenged"), u64_xdr(1)],
                map_xdr(vec![
                    ("consumer", consumer2.clone()),
                    ("evidence_hash", bytes32_val(0x55)),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                34,
                vec![symbol_xdr("lease_challenge_resolved"), u64_xdr(1)],
                map_xdr(vec![
                    ("admin", admin2.clone()),
                    ("schema_version", ScVal::U32(1)),
                    ("upheld", ScVal::Bool(false)),
                ]),
            ),
            raw_event(
                35,
                vec![symbol_xdr("lease_settled"), u64_xdr(1)],
                map_xdr(vec![
                    ("payout", ScVal::I128(Int128Parts { hi: 0, lo: 878 })),
                    ("protocol_fee", ScVal::I128(Int128Parts { hi: 0, lo: 22 })),
                    ("provider", provider.clone()),
                    ("refund", ScVal::I128(Int128Parts { hi: 0, lo: 600 })),
                    ("schema_version", ScVal::U32(1)),
                    ("verified_calls", ScVal::U32(6)),
                ]),
            ),
            // Lease 2: early-cancel flow (requested -> rejected -> requested -> withdrawn -> requested -> cancelled)
            raw_event(
                36,
                vec![symbol_xdr("lease_created"), u64_xdr(2)],
                map_xdr(vec![
                    ("allocated_calls", ScVal::U32(10)),
                    ("consumer", consumer1.clone()),
                    ("expires_at", ScVal::U64(6_000)),
                    (
                        "locked_deposit",
                        ScVal::I128(Int128Parts { hi: 0, lo: 1500 }),
                    ),
                    ("rate_per_call", ScVal::I128(Int128Parts { hi: 0, lo: 150 })),
                    ("schema_version", ScVal::U32(1)),
                    ("service_id", ScVal::U64(1)),
                ]),
            ),
            raw_event(
                37,
                vec![symbol_xdr("lease_cancellation_requested"), u64_xdr(2)],
                map_xdr(vec![
                    ("consumer", consumer1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                38,
                vec![symbol_xdr("lease_cancellation_rejected"), u64_xdr(2)],
                map_xdr(vec![
                    ("provider", provider.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                39,
                vec![symbol_xdr("lease_cancellation_requested"), u64_xdr(2)],
                map_xdr(vec![
                    ("consumer", consumer1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                40,
                vec![symbol_xdr("lease_cancellation_withdrawn"), u64_xdr(2)],
                map_xdr(vec![
                    ("consumer", consumer1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                41,
                vec![symbol_xdr("lease_cancellation_requested"), u64_xdr(2)],
                map_xdr(vec![
                    ("consumer", consumer1.clone()),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
            raw_event(
                42,
                vec![symbol_xdr("lease_cancelled"), u64_xdr(2)],
                map_xdr(vec![
                    ("consumer", consumer1.clone()),
                    ("payout", ScVal::I128(Int128Parts { hi: 0, lo: 300 })),
                    ("provider", provider.clone()),
                    ("refund", ScVal::I128(Int128Parts { hi: 0, lo: 1200 })),
                    ("schema_version", ScVal::U32(1)),
                    ("verified_calls", ScVal::U32(2)),
                ]),
            ),
            // Lease 3: created -> revoked
            raw_event(
                43,
                vec![symbol_xdr("lease_created"), u64_xdr(3)],
                map_xdr(vec![
                    ("allocated_calls", ScVal::U32(5)),
                    ("consumer", consumer1.clone()),
                    ("expires_at", ScVal::U64(7_000)),
                    (
                        "locked_deposit",
                        ScVal::I128(Int128Parts { hi: 0, lo: 750 }),
                    ),
                    ("rate_per_call", ScVal::I128(Int128Parts { hi: 0, lo: 150 })),
                    ("schema_version", ScVal::U32(1)),
                    ("service_id", ScVal::U64(1)),
                ]),
            ),
            raw_event(
                44,
                vec![symbol_xdr("lease_revoked"), u64_xdr(3)],
                map_xdr(vec![
                    ("consumer", consumer1.clone()),
                    ("refund", ScVal::I128(Int128Parts { hi: 0, lo: 750 })),
                    ("schema_version", ScVal::U32(1)),
                ]),
            ),
        ];

        let mut ledger = LeaseLedger::new();
        for ev in &fixtures {
            let parsed = parse_event(ev).unwrap_or_else(|| {
                panic!("Failed to parse event at ledger {:?}", ev.ledger);
            });
            ledger.apply_event(&parsed, ev.ledger.unwrap());
        }

        assert_eq!(ledger.last_indexed_ledger, 44);
        assert_eq!(ledger.admin.as_deref(), Some(admin2_str.as_str()));
        assert!(ledger.pending_admin.is_none());
        assert_eq!(ledger.escrow_token.as_deref(), Some(token_str.as_str()));
        assert_eq!(ledger.protocol_fee_bps, Some(250));
        assert_eq!(
            ledger.fee_recipient.as_deref(),
            Some(fee_recipient_str.as_str())
        );
        assert!(!ledger.paused);
        assert!(ledger.pending_upgrade.is_none());
        assert_eq!(ledger.current_wasm_hash, Some("bb".repeat(32)));
        assert_eq!(ledger.storage_schema_version, Some(2));

        let svc = ledger.services.get(&1).expect("Service 1 should exist");
        assert_eq!(svc.provider, provider_str);
        assert_eq!(svc.rate_per_call, 150);
        assert_eq!(svc.endpoint_hash, "22".repeat(32));
        assert_eq!(svc.attestor, Some("33".repeat(32)));
        assert!(!svc.is_active);

        let lease1 = ledger.leases.get(&1).expect("Lease 1 should exist");
        assert_eq!(lease1.consumer, consumer2_str);
        assert_eq!(lease1.delegate.as_deref(), Some(delegate_str.as_str()));
        assert_eq!(lease1.status, LeaseLifecycleStatus::Settled);
        assert!(lease1.settled);
        assert!(!lease1.challenged);
        assert_eq!(lease1.challenge_upheld, Some(false));
        assert_eq!(lease1.payout, Some(878));
        assert_eq!(lease1.protocol_fee, Some(22));
        assert_eq!(lease1.refund, Some(600));
        assert_eq!(lease1.rate_per_call, Some(150));

        let lease2 = ledger.leases.get(&2).expect("Lease 2 should exist");
        assert_eq!(lease2.consumer, consumer1_str);
        assert_eq!(lease2.status, LeaseLifecycleStatus::Cancelled);
        assert!(lease2.settled);
        assert!(!lease2.cancellation_requested);
        assert_eq!(lease2.used_calls, 2);
        assert_eq!(lease2.payout, Some(300));
        assert_eq!(lease2.refund, Some(1200));

        let lease3 = ledger.leases.get(&3).expect("Lease 3 should exist");
        assert_eq!(lease3.status, LeaseLifecycleStatus::Revoked);
        assert!(lease3.settled);
        assert!(lease3.revoked);
        assert_eq!(lease3.used_calls, 0);
        assert_eq!(lease3.payout, Some(0));
        assert_eq!(lease3.refund, Some(750));
    }

    #[test]
    fn test_optional_none_fields_decoded() {
        let admin = account_val(1);
        let provider = account_val(2);

        let fee_clear = raw_event(
            50,
            vec![symbol_xdr("protocol_fee_set")],
            map_xdr(vec![
                ("admin", admin),
                ("fee_bps", ScVal::U32(0)),
                ("fee_recipient", ScVal::Void),
                ("schema_version", ScVal::U32(1)),
            ]),
        );
        match parse_event(&fee_clear).expect("Should parse cleared fee") {
            ParsedEvent::ProtocolFeeSet {
                fee_bps,
                fee_recipient,
                ..
            } => {
                assert_eq!(fee_bps, 0);
                assert_eq!(fee_recipient, None);
            }
            _ => panic!("Expected ProtocolFeeSet"),
        }

        let attestor_clear = raw_event(
            51,
            vec![symbol_xdr("service_attestor_set"), u64_xdr(9)],
            map_xdr(vec![
                ("attestor", ScVal::Void),
                ("provider", provider),
                ("schema_version", ScVal::U32(1)),
            ]),
        );
        match parse_event(&attestor_clear).expect("Should parse cleared attestor") {
            ParsedEvent::ServiceAttestorSet {
                service_id,
                attestor,
                ..
            } => {
                assert_eq!(service_id, 9);
                assert_eq!(attestor, None);
            }
            _ => panic!("Expected ServiceAttestorSet"),
        }
    }

    #[test]
    fn test_ledger_reconciliation_and_persistence() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "keylease_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger_path = tmp_dir.join("ledger.json");

        let mut ledger = LeaseLedger::new();
        let created_ev = ParsedEvent::LeaseCreated {
            lease_id: 1,
            schema_version: 1,
            service_id: 2,
            consumer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF".into(),
            allocated_calls: 100,
            expires_at: 10_000,
            locked_deposit: 5_000,
            rate_per_call: Some(50),
        };

        ledger.apply_event(&created_ev, 1000);
        assert_eq!(ledger.leases.len(), 1);
        let rec = ledger.leases.get(&1).unwrap();
        assert_eq!(rec.lease_id, 1);
        assert_eq!(rec.allocated_calls, 100);
        assert_eq!(rec.locked_deposit, 5_000);
        assert!(!rec.settled);

        let settled_ev = ParsedEvent::LeaseSettled {
            lease_id: 1,
            schema_version: 1,
            provider: "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBHP4".into(),
            verified_calls: 80,
            payout: 4_000,
            protocol_fee: 0,
            refund: 1_000,
        };

        ledger.apply_event(&settled_ev, 1010);
        let settled_rec = ledger.leases.get(&1).unwrap();
        assert!(settled_rec.settled);
        assert_eq!(settled_rec.used_calls, 80);
        assert_eq!(settled_rec.payout, Some(4_000));
        assert_eq!(settled_rec.refund, Some(1_000));
        assert_eq!(settled_rec.settled_ledger, Some(1010));

        ledger.save(&ledger_path).expect("Failed to save ledger");
        let loaded = LeaseLedger::load_or_create(&ledger_path).expect("Failed to load ledger");
        assert_eq!(loaded, ledger);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    fn create_lease_created_val_xdr() -> String {
        let entries = vec![
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("allocated_calls".try_into().unwrap())),
                val: ScVal::U32(10),
            },
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("consumer".try_into().unwrap())),
                val: account_val(1),
            },
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("expires_at".try_into().unwrap())),
                val: ScVal::U64(5000),
            },
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("locked_deposit".try_into().unwrap())),
                val: ScVal::I128(Int128Parts { hi: 0, lo: 1000 }),
            },
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("service_id".try_into().unwrap())),
                val: ScVal::U64(1),
            },
        ];
        let val = ScVal::Map(Some(ScMap(entries.try_into().unwrap())));
        val.to_xdr_base64(Limits::none()).unwrap()
    }

    fn create_lease_settled_val_xdr() -> String {
        let entries = vec![
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("payout".try_into().unwrap())),
                val: ScVal::I128(Int128Parts { hi: 0, lo: 600 }),
            },
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("provider".try_into().unwrap())),
                val: account_val(2),
            },
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("refund".try_into().unwrap())),
                val: ScVal::I128(Int128Parts { hi: 0, lo: 400 }),
            },
            ScMapEntry {
                key: ScVal::Symbol(ScSymbol("verified_calls".try_into().unwrap())),
                val: ScVal::U32(6),
            },
        ];
        let val = ScVal::Map(Some(ScMap(entries.try_into().unwrap())));
        val.to_xdr_base64(Limits::none()).unwrap()
    }
}
