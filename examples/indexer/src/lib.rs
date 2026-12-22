use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use stellar_xdr::curr::{Limits, ReadXdr, ScAddress, ScBytes, ScMap, ScMapEntry, ScVal};

pub const CHECKPOINT_VERSION: u32 = 1;
pub const SUPPORTED_EVENT_SCHEMA_VERSION: u32 = 2;

fn default_checkpoint_version() -> u32 {
    CHECKPOINT_VERSION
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
    pub settled: bool,
    pub provider: Option<String>,
    pub payout: Option<i128>,
    pub refund: Option<i128>,
    pub created_ledger: u32,
    pub settled_ledger: Option<u32>,
    #[serde(default)]
    pub rate_per_call: Option<i128>,
    #[serde(default)]
    pub protocol_fee: Option<i128>,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseLedger {
    #[serde(default = "default_checkpoint_version")]
    pub checkpoint_version: u32,
    pub leases: BTreeMap<u64, LeaseRecord>,
    pub last_indexed_ledger: u32,
}

impl Default for LeaseLedger {
    fn default() -> Self {
        Self {
            checkpoint_version: CHECKPOINT_VERSION,
            leases: BTreeMap::new(),
            last_indexed_ledger: 0,
        }
    }
}

impl LeaseLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_or_create<P: AsRef<Path>>(path: P) -> std::io::Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::new());
        }
        let data = fs::read_to_string(path)?;
        if data.trim().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "checkpoint file '{}' is empty; delete it or pass --reset to start fresh",
                    path.display()
                ),
            ));
        }
        let ledger: Self = serde_json::from_str(&data).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "corrupt checkpoint file '{}': {e}; back up or delete it (or pass --reset) to re-index",
                    path.display()
                ),
            )
        })?;
        if ledger.checkpoint_version > CHECKPOINT_VERSION {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "unsupported checkpoint version {} in '{}' (max supported: {})",
                    ledger.checkpoint_version,
                    path.display(),
                    CHECKPOINT_VERSION
                ),
            ));
        }
        Ok(ledger)
    }

    pub fn save<P: AsRef<Path>>(&self, path: P) -> std::io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let tmp_name = format!(
            "{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("lease_ledger"),
            std::process::id()
        );
        let tmp_path = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => PathBuf::from(tmp_name),
        };

        let mut file = File::create(&tmp_path)?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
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

    pub fn apply_event(&mut self, event: &ParsedEvent, ledger: u32) {
        self.advance_cursor(ledger);

        match event {
            ParsedEvent::LeaseCreated {
                lease_id,
                service_id,
                consumer,
                allocated_calls,
                expires_at,
                locked_deposit,
                rate_per_call,
            } => {
                let record = LeaseRecord {
                    lease_id: *lease_id,
                    service_id: *service_id,
                    consumer: consumer.clone(),
                    allocated_calls: *allocated_calls,
                    used_calls: 0,
                    expires_at: *expires_at,
                    locked_deposit: *locked_deposit,
                    settled: false,
                    provider: None,
                    payout: None,
                    refund: None,
                    created_ledger: ledger,
                    settled_ledger: None,
                    rate_per_call: *rate_per_call,
                    protocol_fee: None,
                    revoked: false,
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
            ParsedEvent::LeaseTransferred { lease_id, to, .. } => {
                if let Some(entry) = self.leases.get_mut(lease_id) {
                    entry.consumer = to.clone();
                }
            }
            ParsedEvent::LeaseCancelled {
                lease_id,
                provider,
                consumer,
                verified_calls,
                payout,
                refund,
            } => {
                let entry = self.leases.entry(*lease_id).or_insert_with(|| LeaseRecord {
                    lease_id: *lease_id,
                    service_id: 0,
                    consumer: consumer.clone(),
                    allocated_calls: *verified_calls,
                    used_calls: 0,
                    expires_at: 0,
                    locked_deposit: *payout + *refund,
                    settled: false,
                    provider: None,
                    payout: None,
                    refund: None,
                    created_ledger: ledger,
                    settled_ledger: None,
                    rate_per_call: None,
                    protocol_fee: None,
                    revoked: false,
                });
                entry.settled = true;
                entry.used_calls = *verified_calls;
                entry.provider = Some(provider.clone());
                entry.payout = Some(*payout);
                entry.refund = Some(*refund);
                entry.settled_ledger = Some(ledger);

                println!(
                    "[LEASE_CANCELLED] Lease #{}: provider={} verified_calls={} payout={} stroops refund={} stroops (consumer={})",
                    entry.lease_id,
                    provider,
                    verified_calls,
                    payout,
                    refund,
                    entry.consumer
                );
            }
            ParsedEvent::LeaseSettled {
                lease_id,
                provider,
                verified_calls,
                payout,
                protocol_fee,
                refund,
            } => {
                let entry = self.leases.entry(*lease_id).or_insert_with(|| LeaseRecord {
                    lease_id: *lease_id,
                    service_id: 0,
                    consumer: String::from("unknown"),
                    allocated_calls: *verified_calls,
                    used_calls: 0,
                    expires_at: 0,
                    locked_deposit: *payout + protocol_fee.unwrap_or(0) + *refund,
                    settled: false,
                    provider: None,
                    payout: None,
                    refund: None,
                    created_ledger: ledger,
                    settled_ledger: None,
                    rate_per_call: None,
                    protocol_fee: None,
                    revoked: false,
                });
                entry.settled = true;
                entry.used_calls = *verified_calls;
                entry.provider = Some(provider.clone());
                entry.payout = Some(*payout);
                entry.protocol_fee = *protocol_fee;
                entry.refund = Some(*refund);
                entry.settled_ledger = Some(ledger);

                println!(
                    "[LEASE_SETTLED] Lease #{}: provider={} verified_calls={} payout={} stroops refund={} stroops (consumer={})",
                    entry.lease_id,
                    provider,
                    verified_calls,
                    payout,
                    refund,
                    entry.consumer
                );
            }
            ParsedEvent::LeaseRevoked {
                lease_id,
                consumer,
                refund,
            } => {
                let entry = self.leases.entry(*lease_id).or_insert_with(|| LeaseRecord {
                    lease_id: *lease_id,
                    service_id: 0,
                    consumer: consumer.clone(),
                    allocated_calls: 0,
                    used_calls: 0,
                    expires_at: 0,
                    locked_deposit: *refund,
                    settled: false,
                    provider: None,
                    payout: None,
                    refund: None,
                    created_ledger: ledger,
                    settled_ledger: None,
                    rate_per_call: None,
                    protocol_fee: None,
                    revoked: false,
                });
                entry.settled = true;
                entry.revoked = true;
                entry.payout = Some(0);
                entry.refund = Some(*refund);
                entry.settled_ledger = Some(ledger);

                println!(
                    "[LEASE_REVOKED] Lease #{}: consumer={} refund={} stroops",
                    entry.lease_id, consumer, refund
                );
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedEvent {
    RegistryInitialized {
        admin: String,
    },
    EscrowTokenSet {
        admin: String,
        token: String,
    },
    ProtocolFeeSet {
        admin: String,
        fee_bps: u32,
        fee_recipient: Option<String>,
    },
    ServiceRegistered {
        service_id: u64,
        provider: String,
        rate_per_call: i128,
        endpoint_hash: [u8; 32],
    },
    ServiceStatusChanged {
        service_id: u64,
        provider: String,
        is_active: bool,
    },
    ServiceRateUpdated {
        service_id: u64,
        provider: String,
        rate_per_call: i128,
        endpoint_hash: [u8; 32],
    },
    ServiceAttestorSet {
        service_id: u64,
        provider: String,
        attestor: Option<[u8; 32]>,
    },
    LeaseCreated {
        lease_id: u64,
        service_id: u64,
        consumer: String,
        allocated_calls: u32,
        expires_at: u64,
        locked_deposit: i128,
        rate_per_call: Option<i128>,
    },
    LeaseSettlementProposed {
        lease_id: u64,
        provider: String,
        verified_calls: u32,
        payout: i128,
        refund: i128,
        challengeable_until: u64,
    },
    LeaseChallenged {
        lease_id: u64,
        consumer: String,
        evidence_hash: [u8; 32],
    },
    LeaseChallengeCancelled {
        lease_id: u64,
        consumer: String,
    },
    LeaseChallengeResolved {
        lease_id: u64,
        admin: String,
        upheld: bool,
    },
    LeaseDelegated {
        lease_id: u64,
        delegate: String,
        consumer: String,
    },
    LeaseCancellationRequested {
        lease_id: u64,
        consumer: String,
    },
    LeaseCancellationRejected {
        lease_id: u64,
        provider: String,
    },
    LeaseCancellationWithdrawn {
        lease_id: u64,
        consumer: String,
    },
    LeaseCancelled {
        lease_id: u64,
        provider: String,
        consumer: String,
        verified_calls: u32,
        payout: i128,
        refund: i128,
    },
    LeaseTransferred {
        lease_id: u64,
        from: String,
        to: String,
    },
    LeaseSettled {
        lease_id: u64,
        provider: String,
        verified_calls: u32,
        payout: i128,
        protocol_fee: Option<i128>,
        refund: i128,
    },
    LeaseRevoked {
        lease_id: u64,
        consumer: String,
        refund: i128,
    },
    SchemaMigrated {
        admin: String,
        from_version: u32,
        to_version: u32,
    },
    UpgradeProposed {
        admin: String,
        new_wasm_hash: [u8; 32],
        execute_after: u64,
    },
    UpgradeCancelled {
        admin: String,
        new_wasm_hash: [u8; 32],
    },
    ContractUpgraded {
        admin: String,
        new_wasm_hash: [u8; 32],
        execute_after: u64,
    },
    AdminTransferProposed {
        admin: String,
        new_admin: String,
        expires_at: u64,
    },
    AdminTransferCanceled {
        admin: String,
        new_admin: String,
    },
    AdminTransferAccepted {
        previous_admin: String,
        new_admin: String,
    },
    EmergencyPaused {
        admin: String,
    },
    EmergencyUnpaused {
        admin: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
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
        ScVal::Bool(b) => Some(*b),
        _ => None,
    }
}

pub fn parse_scval_bytes32(val: &ScVal) -> Option<[u8; 32]> {
    match val {
        ScVal::Bytes(ScBytes(bytes)) => bytes.as_slice().try_into().ok(),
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

pub fn parse_scval_option<T, F>(val: &ScVal, parse_inner: F) -> Option<Option<T>>
where
    F: FnOnce(&ScVal) -> Option<T>,
{
    match val {
        ScVal::Void => Some(None),
        other => parse_inner(other).map(Some),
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

fn parse_topic_u64(raw: &RawRpcEvent) -> Option<u64> {
    if raw.topic.len() != 2 {
        return None;
    }
    let topic1 = ScVal::from_xdr_base64(&raw.topic[1], Limits::none()).ok()?;
    parse_scval_u64(&topic1)
}

fn parse_optional_schema_version(entries: &[ScMapEntry]) -> Option<u32> {
    match get_map_entry(entries, "schema_version") {
        None => Some(0),
        Some(val) => {
            let ver = parse_scval_u32(val)?;
            if ver > SUPPORTED_EVENT_SCHEMA_VERSION {
                None
            } else {
                Some(ver)
            }
        }
    }
}

pub fn parse_event(raw: &RawRpcEvent) -> Option<ParsedEvent> {
    if raw.topic.is_empty() {
        return None;
    }

    let topic0 = ScVal::from_xdr_base64(&raw.topic[0], Limits::none()).ok()?;
    let event_name = parse_scval_symbol(&topic0)?;

    let value_val = match &raw.value {
        serde_json::Value::String(b64) => ScVal::from_xdr_base64(b64, Limits::none()).ok()?,
        _ => return None,
    };

    let entries = match value_val {
        ScVal::Map(Some(ScMap(entries))) => entries,
        _ => return None,
    };

    let schema_version = parse_optional_schema_version(&entries)?;

    match event_name.as_str() {
        "registry_initialized" if raw.topic.len() == 1 => Some(ParsedEvent::RegistryInitialized {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
        }),
        "escrow_token_set" if raw.topic.len() == 1 => Some(ParsedEvent::EscrowTokenSet {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
            token: parse_scval_address(get_map_entry(&entries, "token")?)?,
        }),
        "protocol_fee_set" if raw.topic.len() == 1 => Some(ParsedEvent::ProtocolFeeSet {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
            fee_bps: parse_scval_u32(get_map_entry(&entries, "fee_bps")?)?,
            fee_recipient: parse_scval_option(
                get_map_entry(&entries, "fee_recipient")?,
                parse_scval_address,
            )?,
        }),
        "service_registered" => Some(ParsedEvent::ServiceRegistered {
            service_id: parse_topic_u64(raw)?,
            provider: parse_scval_address(get_map_entry(&entries, "provider")?)?,
            rate_per_call: parse_scval_i128(get_map_entry(&entries, "rate_per_call")?)?,
            endpoint_hash: parse_scval_bytes32(get_map_entry(&entries, "endpoint_hash")?)?,
        }),
        "service_status_changed" => Some(ParsedEvent::ServiceStatusChanged {
            service_id: parse_topic_u64(raw)?,
            provider: parse_scval_address(get_map_entry(&entries, "provider")?)?,
            is_active: parse_scval_bool(get_map_entry(&entries, "is_active")?)?,
        }),
        "service_rate_updated" => Some(ParsedEvent::ServiceRateUpdated {
            service_id: parse_topic_u64(raw)?,
            provider: parse_scval_address(get_map_entry(&entries, "provider")?)?,
            rate_per_call: parse_scval_i128(get_map_entry(&entries, "rate_per_call")?)?,
            endpoint_hash: parse_scval_bytes32(get_map_entry(&entries, "endpoint_hash")?)?,
        }),
        "service_attestor_set" => Some(ParsedEvent::ServiceAttestorSet {
            service_id: parse_topic_u64(raw)?,
            provider: parse_scval_address(get_map_entry(&entries, "provider")?)?,
            attestor: parse_scval_option(
                get_map_entry(&entries, "attestor")?,
                parse_scval_bytes32,
            )?,
        }),
        "lease_created" => {
            let lease_id = parse_topic_u64(raw)?;
            let service_id = parse_scval_u64(get_map_entry(&entries, "service_id")?)?;
            let consumer = parse_scval_address(get_map_entry(&entries, "consumer")?)?;
            let allocated_calls = parse_scval_u32(get_map_entry(&entries, "allocated_calls")?)?;
            let expires_at = parse_scval_u64(get_map_entry(&entries, "expires_at")?)?;
            let locked_deposit = parse_scval_i128(get_map_entry(&entries, "locked_deposit")?)?;
            let rate_per_call = match get_map_entry(&entries, "rate_per_call") {
                Some(val) => Some(parse_scval_i128(val)?),
                None if schema_version == 0 => None,
                None => return None,
            };
            Some(ParsedEvent::LeaseCreated {
                lease_id,
                service_id,
                consumer,
                allocated_calls,
                expires_at,
                locked_deposit,
                rate_per_call,
            })
        }
        "lease_settlement_proposed" => Some(ParsedEvent::LeaseSettlementProposed {
            lease_id: parse_topic_u64(raw)?,
            provider: parse_scval_address(get_map_entry(&entries, "provider")?)?,
            verified_calls: parse_scval_u32(get_map_entry(&entries, "verified_calls")?)?,
            payout: parse_scval_i128(get_map_entry(&entries, "payout")?)?,
            refund: parse_scval_i128(get_map_entry(&entries, "refund")?)?,
            challengeable_until: parse_scval_u64(get_map_entry(&entries, "challengeable_until")?)?,
        }),
        "lease_challenged" => Some(ParsedEvent::LeaseChallenged {
            lease_id: parse_topic_u64(raw)?,
            consumer: parse_scval_address(get_map_entry(&entries, "consumer")?)?,
            evidence_hash: parse_scval_bytes32(get_map_entry(&entries, "evidence_hash")?)?,
        }),
        "lease_challenge_cancelled" => Some(ParsedEvent::LeaseChallengeCancelled {
            lease_id: parse_topic_u64(raw)?,
            consumer: parse_scval_address(get_map_entry(&entries, "consumer")?)?,
        }),
        "lease_challenge_resolved" => Some(ParsedEvent::LeaseChallengeResolved {
            lease_id: parse_topic_u64(raw)?,
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
            upheld: parse_scval_bool(get_map_entry(&entries, "upheld")?)?,
        }),
        "lease_delegated" => Some(ParsedEvent::LeaseDelegated {
            lease_id: parse_topic_u64(raw)?,
            delegate: parse_scval_address(get_map_entry(&entries, "delegate")?)?,
            consumer: parse_scval_address(get_map_entry(&entries, "consumer")?)?,
        }),
        "lease_cancellation_requested" => Some(ParsedEvent::LeaseCancellationRequested {
            lease_id: parse_topic_u64(raw)?,
            consumer: parse_scval_address(get_map_entry(&entries, "consumer")?)?,
        }),
        "lease_cancellation_rejected" => Some(ParsedEvent::LeaseCancellationRejected {
            lease_id: parse_topic_u64(raw)?,
            provider: parse_scval_address(get_map_entry(&entries, "provider")?)?,
        }),
        "lease_cancellation_withdrawn" => Some(ParsedEvent::LeaseCancellationWithdrawn {
            lease_id: parse_topic_u64(raw)?,
            consumer: parse_scval_address(get_map_entry(&entries, "consumer")?)?,
        }),
        "lease_cancelled" => Some(ParsedEvent::LeaseCancelled {
            lease_id: parse_topic_u64(raw)?,
            provider: parse_scval_address(get_map_entry(&entries, "provider")?)?,
            consumer: parse_scval_address(get_map_entry(&entries, "consumer")?)?,
            verified_calls: parse_scval_u32(get_map_entry(&entries, "verified_calls")?)?,
            payout: parse_scval_i128(get_map_entry(&entries, "payout")?)?,
            refund: parse_scval_i128(get_map_entry(&entries, "refund")?)?,
        }),
        "lease_transferred" => Some(ParsedEvent::LeaseTransferred {
            lease_id: parse_topic_u64(raw)?,
            from: parse_scval_address(get_map_entry(&entries, "from")?)?,
            to: parse_scval_address(get_map_entry(&entries, "to")?)?,
        }),
        "lease_settled" => {
            let lease_id = parse_topic_u64(raw)?;
            let provider = parse_scval_address(get_map_entry(&entries, "provider")?)?;
            let verified_calls = parse_scval_u32(get_map_entry(&entries, "verified_calls")?)?;
            let payout = parse_scval_i128(get_map_entry(&entries, "payout")?)?;
            let protocol_fee = match get_map_entry(&entries, "protocol_fee") {
                Some(val) => Some(parse_scval_i128(val)?),
                None if schema_version == 0 => None,
                None => return None,
            };
            let refund = parse_scval_i128(get_map_entry(&entries, "refund")?)?;
            Some(ParsedEvent::LeaseSettled {
                lease_id,
                provider,
                verified_calls,
                payout,
                protocol_fee,
                refund,
            })
        }
        "lease_revoked" => Some(ParsedEvent::LeaseRevoked {
            lease_id: parse_topic_u64(raw)?,
            consumer: parse_scval_address(get_map_entry(&entries, "consumer")?)?,
            refund: parse_scval_i128(get_map_entry(&entries, "refund")?)?,
        }),
        "schema_migrated" if raw.topic.len() == 1 => Some(ParsedEvent::SchemaMigrated {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
            from_version: parse_scval_u32(get_map_entry(&entries, "from_version")?)?,
            to_version: parse_scval_u32(get_map_entry(&entries, "to_version")?)?,
        }),
        "upgrade_proposed" if raw.topic.len() == 1 => Some(ParsedEvent::UpgradeProposed {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
            new_wasm_hash: parse_scval_bytes32(get_map_entry(&entries, "new_wasm_hash")?)?,
            execute_after: parse_scval_u64(get_map_entry(&entries, "execute_after")?)?,
        }),
        "upgrade_cancelled" if raw.topic.len() == 1 => Some(ParsedEvent::UpgradeCancelled {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
            new_wasm_hash: parse_scval_bytes32(get_map_entry(&entries, "new_wasm_hash")?)?,
        }),
        "contract_upgraded" if raw.topic.len() == 1 => Some(ParsedEvent::ContractUpgraded {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
            new_wasm_hash: parse_scval_bytes32(get_map_entry(&entries, "new_wasm_hash")?)?,
            execute_after: parse_scval_u64(get_map_entry(&entries, "execute_after")?)?,
        }),
        "admin_transfer_proposed" if raw.topic.len() == 1 => {
            Some(ParsedEvent::AdminTransferProposed {
                admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
                new_admin: parse_scval_address(get_map_entry(&entries, "new_admin")?)?,
                expires_at: parse_scval_u64(get_map_entry(&entries, "expires_at")?)?,
            })
        }
        "admin_transfer_canceled" if raw.topic.len() == 1 => {
            Some(ParsedEvent::AdminTransferCanceled {
                admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
                new_admin: parse_scval_address(get_map_entry(&entries, "new_admin")?)?,
            })
        }
        "admin_transfer_accepted" if raw.topic.len() == 1 => {
            Some(ParsedEvent::AdminTransferAccepted {
                previous_admin: parse_scval_address(get_map_entry(&entries, "previous_admin")?)?,
                new_admin: parse_scval_address(get_map_entry(&entries, "new_admin")?)?,
            })
        }
        "emergency_paused" if raw.topic.len() == 1 => Some(ParsedEvent::EmergencyPaused {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
        }),
        "emergency_unpaused" if raw.topic.len() == 1 => Some(ParsedEvent::EmergencyUnpaused {
            admin: parse_scval_address(get_map_entry(&entries, "admin")?)?,
        }),
        _ => None,
    }
}
