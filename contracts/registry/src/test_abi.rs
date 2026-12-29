extern crate std;

use std::collections::{BTreeMap, BTreeSet};
use std::format;
use std::fs;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

use stellar_xdr::curr::{Limits, ReadXdr, ScSpecEntry};

fn collect_spec_entries() -> Vec<ScSpecEntry> {
    let mut entries: Vec<ScSpecEntry> = Vec::new();

    // Contract functions (exported entry points)
    let fns: Vec<Vec<u8>> = vec![
        crate::KeyLeaseRegistry::spec_xdr_init().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_pause().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_unpause().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_token().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_protocol_fee().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_propose_protocol_fee().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_cancel_protocol_fee().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_execute_protocol_fee().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_propose_upgrade().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_cancel_upgrade().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_execute_upgrade().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_migrate().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_propose_admin().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_cancel_admin_transfer().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_accept_admin().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_register_service().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_service_active().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_retire_service().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_update_service().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_service_attestor().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_service_attestors().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_create_lease().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_create_lease_for().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_create_lease_with_reference().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_create_lease_for_with_reference().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_request_early_cancel().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_withdraw_early_cancel().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_reject_early_cancel().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_approve_early_cancel().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_transfer_lease().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_propose_lease_transfer().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_cancel_lease_transfer().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_accept_lease_transfer().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_settle_lease().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_settle_lease_attested().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_settle_lease_threshold_attested().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_finalize_settlement().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_finalize_settlements().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_challenge_settlement().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_cancel_challenge().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_resolve_challenge().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_revoke_expired_lease().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_bump_service().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_bump_lease().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_admin().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_token().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_protocol_fee().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_pending_upgrade().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_pending_protocol_fee().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_pending_admin().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_pending_lease_transfer().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_version().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_schema_version().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_code_schema_version().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_protocol_constants().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_service_count().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_lease_count().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_service().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_service_attestor().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_service_attestors().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_services_for_provider().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_is_service_retired().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_leases_for_consumer().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_lease().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_lease_bundle().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_quote_lease().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_preview_settlement().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_preview_early_cancel().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_lease_status().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_is_lease_settleable().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_service_stats().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_remaining_calls().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_locked_balance().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_settlement().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_is_paused().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_pause_state().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_services().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_leases().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_usage_delegate().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_usage_delegate().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_active_services().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_challenged_leases().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_revoke_expired_leases().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_bump_services().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_service_limits().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_service_limits().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_service_open_lease_limit().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_service_open_lease_limit().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_approve_early_cancel_attested().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_approve_early_cancel_threshold().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_set_escrow_cap().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_total_locked().to_vec(),
        crate::KeyLeaseRegistry::spec_xdr_get_escrow_cap().to_vec(),
    ];
    for xdr in fns {
        entries.push(ScSpecEntry::from_xdr(xdr, Limits::none()).unwrap());
    }

    // Pin the new bundle return type as well as its function signature.
    entries.push(ScSpecEntry::from_xdr(crate::LeaseBundle::spec_xdr(), Limits::none()).unwrap());

    entries
        .push(ScSpecEntry::from_xdr(crate::BundleSettlement::spec_xdr(), Limits::none()).unwrap());

    entries.push(ScSpecEntry::from_xdr(crate::ChallengePage::spec_xdr(), Limits::none()).unwrap());
    entries.push(ScSpecEntry::from_xdr(crate::ServiceLimits::spec_xdr(), Limits::none()).unwrap());
    entries
        .push(ScSpecEntry::from_xdr(crate::ConsumerLeasePage::spec_xdr(), Limits::none()).unwrap());
    entries
        .push(ScSpecEntry::from_xdr(crate::SettlementPreview::spec_xdr(), Limits::none()).unwrap());
    entries.push(
        ScSpecEntry::from_xdr(crate::EarlyCancelPreview::spec_xdr(), Limits::none()).unwrap(),
    );
    entries
        .push(ScSpecEntry::from_xdr(crate::ProtocolConstants::spec_xdr(), Limits::none()).unwrap());
    entries.push(
        ScSpecEntry::from_xdr(crate::PendingProtocolFee::spec_xdr(), Limits::none()).unwrap(),
    );
    entries.push(ScSpecEntry::from_xdr(crate::PauseState::spec_xdr(), Limits::none()).unwrap());

    // Events
    let events: Vec<Vec<u8>> = vec![
        crate::events::RegistryInitialized::spec_xdr().to_vec(),
        crate::events::EscrowTokenSet::spec_xdr().to_vec(),
        crate::events::ProtocolFeeSet::spec_xdr().to_vec(),
        crate::events::ProtocolFeeProposed::spec_xdr().to_vec(),
        crate::events::ProtocolFeeCanceled::spec_xdr().to_vec(),
        crate::events::ProtocolFeeExecuted::spec_xdr().to_vec(),
        crate::events::EscrowCapSet::spec_xdr().to_vec(),
        crate::events::ServiceRegistered::spec_xdr().to_vec(),
        crate::events::ServiceStatusChanged::spec_xdr().to_vec(),
        crate::events::ServiceRetired::spec_xdr().to_vec(),
        crate::events::ServiceRateUpdated::spec_xdr().to_vec(),
        crate::events::ServiceAttestorSet::spec_xdr().to_vec(),
        crate::events::ServiceAttestorsSet::spec_xdr().to_vec(),
        crate::events::LeaseCreated::spec_xdr().to_vec(),
        crate::events::LeaseTransferred::spec_xdr().to_vec(),
        crate::events::LeaseTransferProposed::spec_xdr().to_vec(),
        crate::events::LeaseTransferCanceled::spec_xdr().to_vec(),
        crate::events::LeaseTransferAccepted::spec_xdr().to_vec(),
        crate::events::LeaseSettlementProposed::spec_xdr().to_vec(),
        crate::events::LeaseChallenged::spec_xdr().to_vec(),
        crate::events::LeaseChallengeCancelled::spec_xdr().to_vec(),
        crate::events::LeaseChallengeResolved::spec_xdr().to_vec(),
        crate::events::LeaseSettled::spec_xdr().to_vec(),
        crate::events::LeaseRevoked::spec_xdr().to_vec(),
        crate::events::UpgradeProposed::spec_xdr().to_vec(),
        crate::events::UpgradeCancelled::spec_xdr().to_vec(),
        crate::events::ContractUpgraded::spec_xdr().to_vec(),
        crate::events::SchemaMigrated::spec_xdr().to_vec(),
        crate::events::AdminTransferProposed::spec_xdr().to_vec(),
        crate::events::AdminTransferCanceled::spec_xdr().to_vec(),
        crate::events::AdminTransferAccepted::spec_xdr().to_vec(),
        crate::events::EmergencyPaused::spec_xdr().to_vec(),
        crate::events::EmergencyUnpaused::spec_xdr().to_vec(),
        crate::events::UsageDelegateChanged::spec_xdr().to_vec(),
        crate::events::ServiceLimitsSet::spec_xdr().to_vec(),
        crate::events::ServiceOpenLeaseLimitSet::spec_xdr().to_vec(),
    ];
    for xdr in events {
        entries.push(ScSpecEntry::from_xdr(xdr, Limits::none()).unwrap());
    }

    // Errors
    entries.push(ScSpecEntry::from_xdr(crate::Error::spec_xdr(), Limits::none()).unwrap());

    entries
}

#[test]
fn abi_snapshot() {
    let entries = collect_spec_entries();
    let json = serde_json::to_string_pretty(&entries).unwrap();
    let snapshot_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("abi_snapshot.json");
    if std::env::var("UPDATE_ABI_SNAPSHOT").as_deref() == Ok("1") {
        fs::write(&snapshot_path, format!("{json}\n")).unwrap();
        return;
    }
    let expected = fs::read_to_string(&snapshot_path)
        .unwrap_or_else(|_| panic!("missing ABI snapshot at {}; run UPDATE_ABI_SNAPSHOT=1 cargo test -p keylease-registry abi_snapshot -- --nocapture", snapshot_path.display()));
    let expected_entries: Vec<ScSpecEntry> = serde_json::from_str(&expected).unwrap();
    assert_eq!(entries, expected_entries, "ABI snapshot mismatch; if this change is intentional, update with UPDATE_ABI_SNAPSHOT=1 cargo test -p keylease-registry abi_snapshot -- --nocapture");
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ErrorDocRow {
    line_number: usize,
    raw_row: String,
    code: u32,
    variant: String,
}

fn extract_snapshot_error_cases(entries: &[ScSpecEntry]) -> Vec<(u32, String)> {
    let error_enum = entries
        .iter()
        .find_map(|entry| match entry {
            ScSpecEntry::UdtErrorEnumV0(spec) if spec.name.to_utf8_string_lossy() == "Error" => {
                Some(spec)
            }
            _ => None,
        })
        .expect("ABI snapshot does not contain the `Error` enum");

    error_enum
        .cases
        .iter()
        .map(|case| (case.value, case.name.to_utf8_string_lossy()))
        .collect()
}

fn parse_error_docs_table(markdown: &str) -> Result<Vec<ErrorDocRow>, Vec<String>> {
    let lines: Vec<&str> = markdown.lines().collect();
    let Some(section_start) = lines
        .iter()
        .position(|line| line.trim() == "## Error codes")
    else {
        return Err(vec![
            "docs/contract-reference.md is missing `## Error codes` section".to_string(),
        ]);
    };

    let section_end = lines[section_start + 1..]
        .iter()
        .position(|line| line.starts_with("## "))
        .map(|offset| section_start + 1 + offset)
        .unwrap_or(lines.len());

    let Some(header_rel) = lines[section_start + 1..section_end]
        .iter()
        .position(|line| line.trim_start().starts_with("| Code |"))
    else {
        return Err(vec![
            "docs/contract-reference.md `## Error codes` section is missing the `| Code | Variant | Meaning |` table".to_string(),
        ]);
    };

    let header_idx = section_start + 1 + header_rel;
    let data_start = header_idx + 2; // skip header and separator row
    let mut rows = Vec::new();
    let mut errors = Vec::new();

    for (offset, line) in lines[data_start..section_end].iter().enumerate() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            break;
        }
        let line_number = data_start + offset + 1;
        let parts: Vec<&str> = trimmed.split('|').collect();
        // A valid 3-column Markdown row `| a | b | c |` splits into 5 parts
        // with empty leading and trailing elements.
        if parts.len() != 5 || !parts[0].trim().is_empty() || !parts[4].trim().is_empty() {
            errors.push(format!(
                "line {line_number}: malformed error table row `{trimmed}`"
            ));
            continue;
        }

        let code_cell = parts[1].trim().trim_matches('`').trim();
        let Ok(code) = code_cell.parse::<u32>() else {
            errors.push(format!(
                "line {line_number}: invalid error code `{code_cell}` in row `{trimmed}`"
            ));
            continue;
        };

        let variant = parts[2].trim().trim_matches('`').trim().to_string();
        if variant.is_empty() {
            errors.push(format!(
                "line {line_number}: empty variant name for code {code} in row `{trimmed}`"
            ));
            continue;
        }

        let meaning = parts[3].trim();
        if meaning.is_empty() {
            errors.push(format!(
                "line {line_number}: empty meaning for code {code} (`{variant}`) in row `{trimmed}`"
            ));
            continue;
        }

        rows.push(ErrorDocRow {
            line_number,
            raw_row: trimmed.to_string(),
            code,
            variant,
        });
    }

    if rows.is_empty() && errors.is_empty() {
        errors.push("docs/contract-reference.md `## Error codes` table has no rows".to_string());
    }

    if errors.is_empty() {
        Ok(rows)
    } else {
        Err(errors)
    }
}

fn diff_error_docs_against_snapshot(
    snapshot_cases: &[(u32, String)],
    doc_rows: &[ErrorDocRow],
) -> Vec<String> {
    let mut diffs = Vec::new();
    let mut seen_codes: BTreeMap<u32, &ErrorDocRow> = BTreeMap::new();
    let mut seen_variants: BTreeMap<&str, &ErrorDocRow> = BTreeMap::new();

    for row in doc_rows {
        if let Some(prev) = seen_codes.insert(row.code, row) {
            diffs.push(format!(
                "duplicate error code {} in docs/contract-reference.md: line {} (`{}`) conflicts with line {} (`{}`)",
                row.code, row.line_number, row.raw_row, prev.line_number, prev.raw_row
            ));
        }
        if let Some(prev) = seen_variants.insert(row.variant.as_str(), row) {
            diffs.push(format!(
                "duplicate error variant `{}` in docs/contract-reference.md: line {} (`{}`) conflicts with line {} (`{}`)",
                row.variant, row.line_number, row.raw_row, prev.line_number, prev.raw_row
            ));
        }
    }

    let mut matched_doc_lines: BTreeSet<usize> = BTreeSet::new();

    for (exp_code, exp_variant) in snapshot_cases {
        let by_variant = doc_rows.iter().find(|r| r.variant == *exp_variant);
        let by_code = doc_rows.iter().find(|r| r.code == *exp_code);

        match (by_variant, by_code) {
            (Some(v_row), Some(c_row)) if v_row.line_number == c_row.line_number => {
                matched_doc_lines.insert(v_row.line_number);
            }
            (Some(v_row), _) => {
                matched_doc_lines.insert(v_row.line_number);
                diffs.push(format!(
                    "renumbered error `{exp_variant}` (expected code {exp_code} in abi_snapshot.json, found code {} at line {}: `{}`)",
                    v_row.code, v_row.line_number, v_row.raw_row
                ));
            }
            (None, Some(c_row)) => {
                matched_doc_lines.insert(c_row.line_number);
                diffs.push(format!(
                    "mismatched error code {exp_code} (expected `{exp_variant}` in abi_snapshot.json, found `{}` at line {}: `{}`)",
                    c_row.variant, c_row.line_number, c_row.raw_row
                ));
            }
            (None, None) => {
                diffs.push(format!(
                    "missing error code {exp_code} (`{exp_variant}`) from docs/contract-reference.md (present in abi_snapshot.json)"
                ));
            }
        }
    }

    for row in doc_rows {
        if !matched_doc_lines.contains(&row.line_number) {
            diffs.push(format!(
                "extra error code {} (`{}`) at line {} in docs/contract-reference.md: `{}` (not in abi_snapshot.json)",
                row.code, row.variant, row.line_number, row.raw_row
            ));
        }
    }

    diffs
}

#[test]
fn error_docs_match_abi_snapshot() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let snapshot_path = manifest_dir.join("abi_snapshot.json");
    let snapshot_raw = fs::read_to_string(&snapshot_path).unwrap_or_else(|e| {
        panic!("failed to read {}: {e}", snapshot_path.display());
    });
    let entries: Vec<ScSpecEntry> = serde_json::from_str(&snapshot_raw).unwrap();
    let snapshot_cases = extract_snapshot_error_cases(&entries);

    let docs_path = manifest_dir.join("../../docs/contract-reference.md");
    let docs_raw = fs::read_to_string(&docs_path).unwrap_or_else(|e| {
        panic!("failed to read {}: {e}", docs_path.display());
    });

    let doc_rows = parse_error_docs_table(&docs_raw).unwrap_or_else(|errors| {
        panic!(
            "failed to parse error table in {}:\n{}",
            docs_path.display(),
            errors.join("\n")
        );
    });

    let diffs = diff_error_docs_against_snapshot(&snapshot_cases, &doc_rows);
    assert!(
        diffs.is_empty(),
        "docs/contract-reference.md error table drifted from contracts/registry/abi_snapshot.json:\n{}",
        diffs.join("\n")
    );
}

#[test]
fn error_docs_diff_detects_missing_extra_and_renumbered_entries() {
    let snapshot = vec![
        (1, "AlreadyInitialized".to_string()),
        (2, "NotInitialized".to_string()),
        (3, "Unauthorized".to_string()),
    ];

    let doc = "\
## Error codes

| Code | Variant | Meaning |
| --- | --- | --- |
| 1 | `AlreadyInitialized` | called twice |
| 99 | `NotInitialized` | renumbered |
| 4 | `UnexpectedVariant` | extra row |
";
    let rows = parse_error_docs_table(doc).unwrap();
    let diffs = diff_error_docs_against_snapshot(&snapshot, &rows);
    let joined = diffs.join("\n");

    assert!(
        joined.contains("renumbered error `NotInitialized` (expected code 2"),
        "expected renumbered diff, got:\n{joined}"
    );
    assert!(
        joined.contains("| 99 | `NotInitialized` | renumbered |"),
        "expected row in renumbered diff, got:\n{joined}"
    );
    assert!(
        joined.contains("missing error code 3 (`Unauthorized`)"),
        "expected missing diff, got:\n{joined}"
    );
    assert!(
        joined.contains("extra error code 4 (`UnexpectedVariant`)"),
        "expected extra diff, got:\n{joined}"
    );
    assert!(
        joined.contains("| 4 | `UnexpectedVariant` | extra row |"),
        "expected row in extra diff, got:\n{joined}"
    );
}

#[test]
fn error_docs_parser_rejects_malformed_and_duplicate_rows() {
    let malformed = "\
## Error codes

| Code | Variant | Meaning |
| --- | --- | --- |
| abc | `AlreadyInitialized` | bad code |
| 2 | `` | missing variant |
";
    let errs = parse_error_docs_table(malformed).unwrap_err();
    assert_eq!(errs.len(), 2);
    assert!(errs[0].contains("line 5") && errs[0].contains("`abc`"));
    assert!(errs[1].contains("line 6") && errs[1].contains("code 2"));

    let snapshot = vec![(1, "AlreadyInitialized".to_string())];
    let duplicate = "\
## Error codes

| Code | Variant | Meaning |
| --- | --- | --- |
| 1 | `AlreadyInitialized` | ok |
| 1 | `AlreadyInitialized` | dup |
";
    let rows = parse_error_docs_table(duplicate).unwrap();
    let diffs = diff_error_docs_against_snapshot(&snapshot, &rows);
    let joined = diffs.join("\n");
    assert!(joined.contains("duplicate error code 1"));
    assert!(joined.contains("duplicate error variant `AlreadyInitialized`"));
}
