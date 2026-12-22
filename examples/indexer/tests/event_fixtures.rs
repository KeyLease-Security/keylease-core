use keylease_indexer::{
    parse_event, LeaseLedger, ParsedEvent, RawRpcEvent, CHECKPOINT_VERSION,
    SUPPORTED_EVENT_SCHEMA_VERSION,
};
use std::fs;
use std::path::Path;
use stellar_xdr::curr::{
    AccountId, ContractId, Hash, Int128Parts, Limits, PublicKey, ScAddress, ScBytes, ScMap,
    ScMapEntry, ScSymbol, ScVal, Uint256, WriteXdr,
};

const CONTRACT_ID: &str = "CCEZYHUJUICXVPLH6UC2OFZL2RG23QQ7EMZOWE32WVQPT25DCTIAFH62";

fn sym(s: &str) -> ScVal {
    ScVal::Symbol(ScSymbol(s.try_into().unwrap()))
}

fn entry(key: &str, val: ScVal) -> ScMapEntry {
    ScMapEntry { key: sym(key), val }
}

fn account_addr(seed: u8) -> ScVal {
    ScVal::Address(ScAddress::Account(AccountId(
        PublicKey::PublicKeyTypeEd25519(Uint256([seed; 32])),
    )))
}

fn contract_addr(seed: u8) -> ScVal {
    ScVal::Address(ScAddress::Contract(ContractId(Hash([seed; 32]))))
}

fn bytes32(seed: u8) -> ScVal {
    ScVal::Bytes(ScBytes(vec![seed; 32].try_into().unwrap()))
}

fn i128_val(v: i128) -> ScVal {
    ScVal::I128(Int128Parts {
        hi: (v >> 64) as i64,
        lo: v as u64,
    })
}

fn map_b64(entries: Vec<ScMapEntry>) -> String {
    ScVal::Map(Some(ScMap(entries.try_into().unwrap())))
        .to_xdr_base64(Limits::none())
        .unwrap()
}

fn xdr_b64(val: &ScVal) -> String {
    val.to_xdr_base64(Limits::none()).unwrap()
}

fn make_raw(ledger: u32, topics: Vec<ScVal>, value_b64: String) -> RawRpcEvent {
    RawRpcEvent {
        id: Some(format!("{ledger:016}-0000000001")),
        event_type: Some("contract".into()),
        ledger: Some(ledger),
        ledger_closed_at: Some("2026-12-18T00:00:00Z".into()),
        contract_id: Some(CONTRACT_ID.into()),
        topic: topics.iter().map(xdr_b64).collect(),
        value: serde_json::Value::String(value_b64),
    }
}

fn make_event(ledger: u32, name: &str, id: Option<u64>, fields: Vec<ScMapEntry>) -> RawRpcEvent {
    let mut topics = vec![sym(name)];
    if let Some(id_val) = id {
        topics.push(ScVal::U64(id_val));
    }
    make_raw(ledger, topics, map_b64(fields))
}

#[test]
fn test_parse_all_contract_event_types_with_realistic_layouts() {
    let admin = account_addr(1);
    let new_admin = account_addr(2);
    let provider = account_addr(3);
    let consumer = account_addr(4);
    let delegate = account_addr(5);
    let token = contract_addr(9);
    let recipient = contract_addr(10);

    let cases: Vec<(RawRpcEvent, ParsedEvent)> = vec![
        (
            make_event(
                100,
                "registry_initialized",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("schema_version", ScVal::U32(SUPPORTED_EVENT_SCHEMA_VERSION)),
                ],
            ),
            ParsedEvent::RegistryInitialized {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
            },
        ),
        (
            make_event(
                101,
                "escrow_token_set",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                    entry("token", token.clone()),
                ],
            ),
            ParsedEvent::EscrowTokenSet {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                token: keylease_indexer::parse_scval_address(&token).unwrap(),
            },
        ),
        (
            make_event(
                102,
                "protocol_fee_set",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("fee_bps", ScVal::U32(250)),
                    entry("fee_recipient", recipient.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::ProtocolFeeSet {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                fee_bps: 250,
                fee_recipient: Some(keylease_indexer::parse_scval_address(&recipient).unwrap()),
            },
        ),
        (
            make_event(
                103,
                "service_registered",
                Some(1),
                vec![
                    entry("endpoint_hash", bytes32(0xAA)),
                    entry("provider", provider.clone()),
                    entry("rate_per_call", i128_val(1_000_000)),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::ServiceRegistered {
                service_id: 1,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
                rate_per_call: 1_000_000,
                endpoint_hash: [0xAA; 32],
            },
        ),
        (
            make_event(
                104,
                "service_status_changed",
                Some(1),
                vec![
                    entry("is_active", ScVal::Bool(false)),
                    entry("provider", provider.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::ServiceStatusChanged {
                service_id: 1,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
                is_active: false,
            },
        ),
        (
            make_event(
                105,
                "service_rate_updated",
                Some(1),
                vec![
                    entry("endpoint_hash", bytes32(0xBB)),
                    entry("provider", provider.clone()),
                    entry("rate_per_call", i128_val(2_000_000)),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::ServiceRateUpdated {
                service_id: 1,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
                rate_per_call: 2_000_000,
                endpoint_hash: [0xBB; 32],
            },
        ),
        (
            make_event(
                106,
                "service_attestor_set",
                Some(1),
                vec![
                    entry("attestor", bytes32(0xCC)),
                    entry("provider", provider.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::ServiceAttestorSet {
                service_id: 1,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
                attestor: Some([0xCC; 32]),
            },
        ),
        (
            make_event(
                107,
                "lease_created",
                Some(42),
                vec![
                    entry("allocated_calls", ScVal::U32(500)),
                    entry("consumer", consumer.clone()),
                    entry("expires_at", ScVal::U64(1_735_689_600)),
                    entry("locked_deposit", i128_val(500_000_000)),
                    entry("rate_per_call", i128_val(1_000_000)),
                    entry("schema_version", ScVal::U32(1)),
                    entry("service_id", ScVal::U64(1)),
                ],
            ),
            ParsedEvent::LeaseCreated {
                lease_id: 42,
                service_id: 1,
                consumer: keylease_indexer::parse_scval_address(&consumer).unwrap(),
                allocated_calls: 500,
                expires_at: 1_735_689_600,
                locked_deposit: 500_000_000,
                rate_per_call: Some(1_000_000),
            },
        ),
        (
            make_event(
                108,
                "lease_delegated",
                Some(42),
                vec![
                    entry("consumer", consumer.clone()),
                    entry("delegate", delegate.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::LeaseDelegated {
                lease_id: 42,
                delegate: keylease_indexer::parse_scval_address(&delegate).unwrap(),
                consumer: keylease_indexer::parse_scval_address(&consumer).unwrap(),
            },
        ),
        (
            make_event(
                109,
                "lease_transferred",
                Some(42),
                vec![
                    entry("from", consumer.clone()),
                    entry("schema_version", ScVal::U32(1)),
                    entry("to", new_admin.clone()),
                ],
            ),
            ParsedEvent::LeaseTransferred {
                lease_id: 42,
                from: keylease_indexer::parse_scval_address(&consumer).unwrap(),
                to: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
            },
        ),
        (
            make_event(
                110,
                "lease_settlement_proposed",
                Some(42),
                vec![
                    entry("challengeable_until", ScVal::U64(1_735_776_000)),
                    entry("payout", i128_val(312_000_000)),
                    entry("provider", provider.clone()),
                    entry("refund", i128_val(180_000_000)),
                    entry("schema_version", ScVal::U32(1)),
                    entry("verified_calls", ScVal::U32(320)),
                ],
            ),
            ParsedEvent::LeaseSettlementProposed {
                lease_id: 42,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
                verified_calls: 320,
                payout: 312_000_000,
                refund: 180_000_000,
                challengeable_until: 1_735_776_000,
            },
        ),
        (
            make_event(
                111,
                "lease_challenged",
                Some(42),
                vec![
                    entry("consumer", new_admin.clone()),
                    entry("evidence_hash", bytes32(0xDD)),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::LeaseChallenged {
                lease_id: 42,
                consumer: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
                evidence_hash: [0xDD; 32],
            },
        ),
        (
            make_event(
                112,
                "lease_challenge_cancelled",
                Some(42),
                vec![
                    entry("consumer", new_admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::LeaseChallengeCancelled {
                lease_id: 42,
                consumer: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
            },
        ),
        (
            make_event(
                113,
                "lease_challenge_resolved",
                Some(42),
                vec![
                    entry("admin", admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                    entry("upheld", ScVal::Bool(false)),
                ],
            ),
            ParsedEvent::LeaseChallengeResolved {
                lease_id: 42,
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                upheld: false,
            },
        ),
        (
            make_event(
                114,
                "lease_cancellation_requested",
                Some(42),
                vec![
                    entry("consumer", new_admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::LeaseCancellationRequested {
                lease_id: 42,
                consumer: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
            },
        ),
        (
            make_event(
                115,
                "lease_cancellation_rejected",
                Some(42),
                vec![
                    entry("provider", provider.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::LeaseCancellationRejected {
                lease_id: 42,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
            },
        ),
        (
            make_event(
                116,
                "lease_cancellation_withdrawn",
                Some(42),
                vec![
                    entry("consumer", new_admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::LeaseCancellationWithdrawn {
                lease_id: 42,
                consumer: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
            },
        ),
        (
            make_event(
                117,
                "lease_cancelled",
                Some(43),
                vec![
                    entry("consumer", consumer.clone()),
                    entry("payout", i128_val(100_000_000)),
                    entry("provider", provider.clone()),
                    entry("refund", i128_val(400_000_000)),
                    entry("schema_version", ScVal::U32(1)),
                    entry("verified_calls", ScVal::U32(100)),
                ],
            ),
            ParsedEvent::LeaseCancelled {
                lease_id: 43,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
                consumer: keylease_indexer::parse_scval_address(&consumer).unwrap(),
                verified_calls: 100,
                payout: 100_000_000,
                refund: 400_000_000,
            },
        ),
        (
            make_event(
                118,
                "lease_settled",
                Some(42),
                vec![
                    entry("payout", i128_val(312_000_000)),
                    entry("protocol_fee", i128_val(8_000_000)),
                    entry("provider", provider.clone()),
                    entry("refund", i128_val(180_000_000)),
                    entry("schema_version", ScVal::U32(1)),
                    entry("verified_calls", ScVal::U32(320)),
                ],
            ),
            ParsedEvent::LeaseSettled {
                lease_id: 42,
                provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
                verified_calls: 320,
                payout: 312_000_000,
                protocol_fee: Some(8_000_000),
                refund: 180_000_000,
            },
        ),
        (
            make_event(
                119,
                "lease_revoked",
                Some(44),
                vec![
                    entry("consumer", consumer.clone()),
                    entry("refund", i128_val(250_000_000)),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::LeaseRevoked {
                lease_id: 44,
                consumer: keylease_indexer::parse_scval_address(&consumer).unwrap(),
                refund: 250_000_000,
            },
        ),
        (
            make_event(
                120,
                "schema_migrated",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("from_version", ScVal::U32(0)),
                    entry("schema_version", ScVal::U32(1)),
                    entry("to_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::SchemaMigrated {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                from_version: 0,
                to_version: 1,
            },
        ),
        (
            make_event(
                121,
                "upgrade_proposed",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("execute_after", ScVal::U64(1_735_776_000)),
                    entry("new_wasm_hash", bytes32(0xEE)),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::UpgradeProposed {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                new_wasm_hash: [0xEE; 32],
                execute_after: 1_735_776_000,
            },
        ),
        (
            make_event(
                122,
                "upgrade_cancelled",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("new_wasm_hash", bytes32(0xEE)),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::UpgradeCancelled {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                new_wasm_hash: [0xEE; 32],
            },
        ),
        (
            make_event(
                123,
                "contract_upgraded",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("execute_after", ScVal::U64(1_735_776_000)),
                    entry("new_wasm_hash", bytes32(0xFF)),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::ContractUpgraded {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                new_wasm_hash: [0xFF; 32],
                execute_after: 1_735_776_000,
            },
        ),
        (
            make_event(
                124,
                "admin_transfer_proposed",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("expires_at", ScVal::U64(1_736_294_400)),
                    entry("new_admin", new_admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::AdminTransferProposed {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                new_admin: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
                expires_at: 1_736_294_400,
            },
        ),
        (
            make_event(
                125,
                "admin_transfer_canceled",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("new_admin", new_admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::AdminTransferCanceled {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                new_admin: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
            },
        ),
        (
            make_event(
                126,
                "admin_transfer_accepted",
                None,
                vec![
                    entry("new_admin", new_admin.clone()),
                    entry("previous_admin", admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::AdminTransferAccepted {
                previous_admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
                new_admin: keylease_indexer::parse_scval_address(&new_admin).unwrap(),
            },
        ),
        (
            make_event(
                127,
                "emergency_paused",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::EmergencyPaused {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
            },
        ),
        (
            make_event(
                128,
                "emergency_unpaused",
                None,
                vec![
                    entry("admin", admin.clone()),
                    entry("schema_version", ScVal::U32(1)),
                ],
            ),
            ParsedEvent::EmergencyUnpaused {
                admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
            },
        ),
    ];

    // Check every variant against its expected ParsedEvent.
    assert_eq!(cases.len(), 29);
    for (raw, expected) in &cases {
        let parsed = parse_event(raw).unwrap_or_else(|| {
            panic!("failed to parse event at ledger {:?}", raw.ledger);
        });
        assert_eq!(&parsed, expected);
    }

    // Verify zero-seed account encodes to the canonical Stellar zero public key.
    assert_eq!(
        keylease_indexer::parse_scval_address(&account_addr(0)).unwrap(),
        "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"
    );
}

#[test]
fn test_optional_none_fields_decoded() {
    let admin = account_addr(1);
    let provider = account_addr(3);

    let fee_cleared = make_event(
        200,
        "protocol_fee_set",
        None,
        vec![
            entry("admin", admin.clone()),
            entry("fee_bps", ScVal::U32(0)),
            entry("fee_recipient", ScVal::Void),
            entry("schema_version", ScVal::U32(1)),
        ],
    );
    assert_eq!(
        parse_event(&fee_cleared),
        Some(ParsedEvent::ProtocolFeeSet {
            admin: keylease_indexer::parse_scval_address(&admin).unwrap(),
            fee_bps: 0,
            fee_recipient: None,
        })
    );

    let attestor_cleared = make_event(
        201,
        "service_attestor_set",
        Some(9),
        vec![
            entry("attestor", ScVal::Void),
            entry("provider", provider.clone()),
            entry("schema_version", ScVal::U32(1)),
        ],
    );
    assert_eq!(
        parse_event(&attestor_cleared),
        Some(ParsedEvent::ServiceAttestorSet {
            service_id: 9,
            provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
            attestor: None,
        })
    );
}

#[test]
fn test_legacy_rev0_events_without_schema_version_decode() {
    let consumer = account_addr(4);
    let provider = account_addr(3);

    let rev0_created = make_event(
        50,
        "lease_created",
        Some(7),
        vec![
            entry("allocated_calls", ScVal::U32(10)),
            entry("consumer", consumer.clone()),
            entry("expires_at", ScVal::U64(5000)),
            entry("locked_deposit", i128_val(1000)),
            entry("service_id", ScVal::U64(1)),
        ],
    );
    assert_eq!(
        parse_event(&rev0_created),
        Some(ParsedEvent::LeaseCreated {
            lease_id: 7,
            service_id: 1,
            consumer: keylease_indexer::parse_scval_address(&consumer).unwrap(),
            allocated_calls: 10,
            expires_at: 5000,
            locked_deposit: 1000,
            rate_per_call: None,
        })
    );

    let rev0_settled = make_event(
        55,
        "lease_settled",
        Some(7),
        vec![
            entry("payout", i128_val(600)),
            entry("provider", provider.clone()),
            entry("refund", i128_val(400)),
            entry("verified_calls", ScVal::U32(6)),
        ],
    );
    assert_eq!(
        parse_event(&rev0_settled),
        Some(ParsedEvent::LeaseSettled {
            lease_id: 7,
            provider: keylease_indexer::parse_scval_address(&provider).unwrap(),
            verified_calls: 6,
            payout: 600,
            protocol_fee: None,
            refund: 400,
        })
    );
}

#[test]
fn test_rejects_unknown_events_and_malformed_payloads_without_panicking() {
    let consumer = account_addr(4);
    let admin = account_addr(1);

    // 1. Unknown event name (1 topic and 2 topics)
    let unknown_1 = make_event(
        300,
        "unknown_event",
        None,
        vec![entry("schema_version", ScVal::U32(1))],
    );
    let unknown_2 = make_event(
        301,
        "other_event",
        Some(42),
        vec![entry("schema_version", ScVal::U32(1))],
    );
    assert_eq!(parse_event(&unknown_1), None);
    assert_eq!(parse_event(&unknown_2), None);

    // 2. Empty topic list and wrong topic arity
    let empty_topics = make_raw(302, vec![], map_b64(vec![]));
    let missing_id_topic = make_raw(
        303,
        vec![sym("lease_created")],
        map_b64(vec![
            entry("allocated_calls", ScVal::U32(10)),
            entry("consumer", consumer.clone()),
            entry("expires_at", ScVal::U64(5000)),
            entry("locked_deposit", i128_val(1000)),
            entry("service_id", ScVal::U64(1)),
        ]),
    );
    let extra_id_topic = make_raw(
        304,
        vec![sym("registry_initialized"), ScVal::U64(1)],
        map_b64(vec![entry("admin", admin.clone())]),
    );
    assert_eq!(parse_event(&empty_topics), None);
    assert_eq!(parse_event(&missing_id_topic), None);
    assert_eq!(parse_event(&extra_id_topic), None);

    // 3. Wrong topic ScVal types (U32 instead of Symbol; Symbol instead of U64)
    let bad_topic0 = make_raw(305, vec![ScVal::U32(1)], map_b64(vec![]));
    let bad_topic1 = make_raw(
        306,
        vec![sym("lease_revoked"), sym("not_u64")],
        map_b64(vec![
            entry("consumer", consumer.clone()),
            entry("refund", i128_val(100)),
            entry("schema_version", ScVal::U32(1)),
        ]),
    );
    assert_eq!(parse_event(&bad_topic0), None);
    assert_eq!(parse_event(&bad_topic1), None);

    // 4. Invalid base64 / invalid XDR / non-string JSON value / non-map ScVal
    let bad_b64_topic = RawRpcEvent {
        id: None,
        event_type: None,
        ledger: Some(307),
        ledger_closed_at: None,
        contract_id: None,
        topic: vec!["!!!not_base64!!!".into()],
        value: serde_json::Value::String(xdr_b64(&ScVal::Void)),
    };
    let bad_b64_val = RawRpcEvent {
        id: None,
        event_type: None,
        ledger: Some(308),
        ledger_closed_at: None,
        contract_id: None,
        topic: vec![xdr_b64(&sym("emergency_paused"))],
        value: serde_json::Value::String("not-valid-xdr".into()),
    };
    let non_string_val = RawRpcEvent {
        id: None,
        event_type: None,
        ledger: Some(309),
        ledger_closed_at: None,
        contract_id: None,
        topic: vec![xdr_b64(&sym("emergency_paused"))],
        value: serde_json::json!({"unexpected": true}),
    };
    let non_map_val = make_raw(
        310,
        vec![sym("emergency_paused")],
        xdr_b64(&ScVal::U32(999)),
    );
    let none_map_val = make_raw(
        311,
        vec![sym("emergency_paused")],
        xdr_b64(&ScVal::Map(None)),
    );
    assert_eq!(parse_event(&bad_b64_topic), None);
    assert_eq!(parse_event(&bad_b64_val), None);
    assert_eq!(parse_event(&non_string_val), None);
    assert_eq!(parse_event(&non_map_val), None);
    assert_eq!(parse_event(&none_map_val), None);

    // 5. Missing required field, wrong field type, wrong Option type, unsupported schema_version
    let missing_field = make_event(
        312,
        "lease_created",
        Some(1),
        vec![
            entry("allocated_calls", ScVal::U32(10)),
            entry("consumer", consumer.clone()),
            entry("schema_version", ScVal::U32(1)),
            entry("service_id", ScVal::U64(1)),
        ],
    );
    let wrong_field_type = make_event(
        313,
        "lease_revoked",
        Some(1),
        vec![
            entry("consumer", ScVal::U32(123)),
            entry("refund", i128_val(100)),
            entry("schema_version", ScVal::U32(1)),
        ],
    );
    let wrong_option_type = make_event(
        314,
        "protocol_fee_set",
        None,
        vec![
            entry("admin", admin.clone()),
            entry("fee_bps", ScVal::U32(100)),
            entry("fee_recipient", ScVal::U32(77)),
            entry("schema_version", ScVal::U32(1)),
        ],
    );
    let future_schema = make_event(
        315,
        "emergency_paused",
        None,
        vec![
            entry("admin", admin.clone()),
            entry("schema_version", ScVal::U32(99)),
        ],
    );
    let bad_schema_type = make_event(
        316,
        "emergency_paused",
        None,
        vec![
            entry("admin", admin),
            entry("schema_version", ScVal::Bool(true)),
        ],
    );
    let bad_bytes_len = make_event(
        317,
        "lease_challenged",
        Some(1),
        vec![
            entry("consumer", consumer),
            entry(
                "evidence_hash",
                ScVal::Bytes(ScBytes(vec![1, 2, 3].try_into().unwrap())),
            ),
            entry("schema_version", ScVal::U32(1)),
        ],
    );
    assert_eq!(parse_event(&missing_field), None);
    assert_eq!(parse_event(&wrong_field_type), None);
    assert_eq!(parse_event(&wrong_option_type), None);
    assert_eq!(parse_event(&future_schema), None);
    assert_eq!(parse_event(&bad_schema_type), None);
    assert_eq!(parse_event(&bad_bytes_len), None);
}

#[test]
fn test_committed_json_fixtures_and_lifecycle_projection() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let valid_raw = fs::read_to_string(manifest_dir.join("fixtures/contract_events.json"))
        .expect("fixtures/contract_events.json must exist");
    let valid_events: Vec<RawRpcEvent> =
        serde_json::from_str(&valid_raw).expect("valid fixture JSON");
    assert_eq!(valid_events.len(), 29);

    let mut ledger = LeaseLedger::new();
    for ev in &valid_events {
        let seq = ev.ledger.expect("fixture event must carry ledger");
        let parsed = parse_event(ev).unwrap_or_else(|| {
            panic!("committed fixture failed to parse at ledger {seq}");
        });
        ledger.apply_event(&parsed, seq);
    }

    assert_eq!(ledger.checkpoint_version, CHECKPOINT_VERSION);
    assert_eq!(ledger.last_indexed_ledger, 128);
    assert_eq!(ledger.leases.len(), 3);

    // Lease 42: created, transferred to new_admin (seed 2), then settled with protocol fee.
    let lease_42 = ledger.leases.get(&42).expect("lease 42 recorded");
    assert!(lease_42.settled);
    assert!(!lease_42.revoked);
    assert_eq!(
        lease_42.consumer,
        keylease_indexer::parse_scval_address(&account_addr(2)).unwrap()
    );
    assert_eq!(lease_42.used_calls, 320);
    assert_eq!(lease_42.payout, Some(312_000_000));
    assert_eq!(lease_42.protocol_fee, Some(8_000_000));
    assert_eq!(lease_42.refund, Some(180_000_000));
    assert_eq!(lease_42.rate_per_call, Some(1_000_000));
    assert_eq!(lease_42.created_ledger, 107);
    assert_eq!(lease_42.settled_ledger, Some(118));

    // Lease 43: early cancelled.
    let lease_43 = ledger.leases.get(&43).expect("lease 43 recorded");
    assert!(lease_43.settled);
    assert!(!lease_43.revoked);
    assert_eq!(lease_43.used_calls, 100);
    assert_eq!(lease_43.payout, Some(100_000_000));
    assert_eq!(lease_43.refund, Some(400_000_000));

    // Lease 44: revoked.
    let lease_44 = ledger.leases.get(&44).expect("lease 44 recorded");
    assert!(lease_44.settled);
    assert!(lease_44.revoked);
    assert_eq!(lease_44.payout, Some(0));
    assert_eq!(lease_44.refund, Some(250_000_000));

    // Malformed / unknown fixture file: every entry must parse to None without panicking.
    let malformed_raw = fs::read_to_string(manifest_dir.join("fixtures/malformed_events.json"))
        .expect("fixtures/malformed_events.json must exist");
    let malformed_events: Vec<RawRpcEvent> =
        serde_json::from_str(&malformed_raw).expect("valid malformed fixture JSON");
    assert!(!malformed_events.is_empty());
    for (idx, ev) in malformed_events.iter().enumerate() {
        assert_eq!(
            parse_event(ev),
            None,
            "malformed fixture #{idx} should have been rejected"
        );
    }
}

#[test]
fn test_checkpoint_missing_corrupt_and_resume_roundtrip() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "keylease_indexer_it_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&tmp_dir).unwrap();

    let missing = tmp_dir.join("missing.json");
    let mut ledger = LeaseLedger::load_or_create(&missing).expect("missing file starts fresh");
    assert_eq!(ledger.last_indexed_ledger, 0);
    assert_eq!(ledger.resolve_start_ledger(None), 0);

    let created = ParsedEvent::LeaseCreated {
        lease_id: 1,
        service_id: 2,
        consumer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF".into(),
        allocated_calls: 100,
        expires_at: 10_000,
        locked_deposit: 5_000,
        rate_per_call: Some(50),
    };
    ledger.apply_event(&created, 1000);
    ledger.advance_cursor(1005);

    let ckpt_path = tmp_dir.join("checkpoint.json");
    ledger.save(&ckpt_path).expect("save checkpoint");

    let reloaded = LeaseLedger::load_or_create(&ckpt_path).expect("reload checkpoint");
    assert_eq!(reloaded, ledger);
    assert_eq!(reloaded.resolve_start_ledger(None), 1006);
    assert_eq!(reloaded.resolve_start_ledger(Some(900)), 900);

    let corrupt = tmp_dir.join("corrupt.json");
    fs::write(&corrupt, "{ broken json").unwrap();
    let err = LeaseLedger::load_or_create(&corrupt).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    let empty = tmp_dir.join("empty.json");
    fs::write(&empty, "  \n").unwrap();
    let err = LeaseLedger::load_or_create(&empty).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    let _ = fs::remove_dir_all(&tmp_dir);
}
