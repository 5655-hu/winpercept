use serde_json::{json, Value};
use std::collections::BTreeSet;
use wp_core::error::{ActionStatus, ErrorCode};
use wp_core::evidence::Evidence;
use wp_core::flight::{
    classify_outcome, sanitize_json_value, FailureTaxonomy, FlightConfig, FlightEnvMeta,
    FlightRecorder, REDACTED_IMAGE_OMITTED,
};
use wp_core::protocol::{FlightRecordAction, FlightRecordReceipt, RawNode, Rect};
use wp_core::redact::{REDACTED_CARD, REDACTED_PASSWORD, REDACTED_SECRET};
use wp_core::zip_store::{build_stored_zip, crc32};

fn sample_raw_node_with_secrets() -> RawNode {
    RawNode {
        runtime_id: Evidence::Known(vec![1, 1]),
        role: "window".into(),
        name: Evidence::Known("Login sk-test1234567890abcdefghijklmnop".into()),
        automation_id: Evidence::Absent,
        class_name: Evidence::Known("TestWin".into()),
        value: Evidence::Absent,
        toggle_state: Evidence::Absent,
        is_enabled: Evidence::Known(true),
        is_offscreen: Evidence::Known(false),
        is_focusable: Evidence::Known(true),
        is_password: Evidence::Known(false),
        rect: Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
        children: vec![RawNode {
            runtime_id: Evidence::Known(vec![1, 2]),
            role: "edit".into(),
            name: Evidence::Known("SuperSecretPassword999".into()),
            automation_id: Evidence::Known("txtPwd".into()),
            class_name: Evidence::Known("Edit".into()),
            value: Evidence::Known("Hunter2SecretValue".into()),
            toggle_state: Evidence::Absent,
            is_enabled: Evidence::Known(true),
            is_offscreen: Evidence::Known(false),
            is_focusable: Evidence::Known(true),
            is_password: Evidence::Known(true),
            rect: Rect {
                left: 10,
                top: 10,
                right: 210,
                bottom: 40,
            },
            children: vec![],
        }],
    }
}

fn parse_stored_zip_entries(zip_bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    assert!(zip_bytes.len() >= 22, "zip too short");
    let eocd_pos = zip_bytes
        .windows(4)
        .rposition(|w| w == [0x50, 0x4B, 0x05, 0x06])
        .expect("missing EOCD signature");
    let total_entries = u16::from_le_bytes([zip_bytes[eocd_pos + 10], zip_bytes[eocd_pos + 11]]);
    let cd_offset = u32::from_le_bytes([
        zip_bytes[eocd_pos + 16],
        zip_bytes[eocd_pos + 17],
        zip_bytes[eocd_pos + 18],
        zip_bytes[eocd_pos + 19],
    ]) as usize;

    let mut pos = cd_offset;
    let mut entries = Vec::new();
    for _ in 0..total_entries {
        assert_eq!(&zip_bytes[pos..pos + 4], &[0x50, 0x4B, 0x01, 0x02]);
        let method = u16::from_le_bytes([zip_bytes[pos + 10], zip_bytes[pos + 11]]);
        assert_eq!(method, 0, "expected METHOD_STORED");
        let expected_crc = u32::from_le_bytes([
            zip_bytes[pos + 16],
            zip_bytes[pos + 17],
            zip_bytes[pos + 18],
            zip_bytes[pos + 19],
        ]);
        let comp_size = u32::from_le_bytes([
            zip_bytes[pos + 20],
            zip_bytes[pos + 21],
            zip_bytes[pos + 22],
            zip_bytes[pos + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([zip_bytes[pos + 28], zip_bytes[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([zip_bytes[pos + 30], zip_bytes[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([zip_bytes[pos + 32], zip_bytes[pos + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            zip_bytes[pos + 42],
            zip_bytes[pos + 43],
            zip_bytes[pos + 44],
            zip_bytes[pos + 45],
        ]) as usize;
        let name = std::str::from_utf8(&zip_bytes[pos + 46..pos + 46 + name_len])
            .unwrap()
            .to_string();

        assert_eq!(
            &zip_bytes[local_offset..local_offset + 4],
            &[0x50, 0x4B, 0x03, 0x04]
        );
        let lfh_name_len =
            u16::from_le_bytes([zip_bytes[local_offset + 26], zip_bytes[local_offset + 27]])
                as usize;
        let lfh_extra_len =
            u16::from_le_bytes([zip_bytes[local_offset + 28], zip_bytes[local_offset + 29]])
                as usize;
        let data_start = local_offset + 30 + lfh_name_len + lfh_extra_len;
        let data = zip_bytes[data_start..data_start + comp_size].to_vec();
        assert_eq!(crc32(&data), expected_crc, "CRC-32 mismatch for {name}");
        entries.push((name, data));

        pos += 46 + name_len + extra_len + comment_len;
    }
    entries
}

#[test]
fn flight_recorder_is_opt_in_and_noops_when_disabled() {
    let cfg = FlightConfig::default();
    assert!(!cfg.enabled);
    assert_eq!(cfg.max_events, 256);
    assert_eq!(cfg.output_dir, None);

    let mut rec = FlightRecorder::default();
    assert!(!rec.is_enabled());
    assert!(rec
        .record_event(
            1000,
            "act",
            Some(FailureTaxonomy::F4ActionNoop),
            Some(ErrorCode::ControlDisabled),
            "disabled",
            json!({"foo": "bar"}),
        )
        .is_none());
    rec.record_tree_pair(1000, 0x1, "snap_1", sample_raw_node_with_secrets(), "win");
    assert_eq!(rec.events_count(), 0);
    assert!(rec.taxonomy_counts().is_empty());
}

#[test]
fn flight_taxonomy_f1_to_f6_classification_and_manifest_counts() {
    assert_eq!(
        classify_outcome(None, None, true, 0),
        Some(FailureTaxonomy::F1ChannelBlind)
    );
    assert_eq!(
        classify_outcome(Some(ErrorCode::ActionUnsupported), None, false, 0),
        Some(FailureTaxonomy::F1ChannelBlind)
    );
    assert_eq!(
        classify_outcome(Some(ErrorCode::RefTombstoned), None, false, 0),
        Some(FailureTaxonomy::F2IdentityDrift)
    );
    assert_eq!(
        classify_outcome(None, None, false, 5),
        Some(FailureTaxonomy::F3BudgetDroppedTarget)
    );
    assert_eq!(
        classify_outcome(Some(ErrorCode::TargetOccluded), None, false, 0),
        Some(FailureTaxonomy::F4ActionNoop)
    );
    assert_eq!(
        classify_outcome(None, Some(ActionStatus::Unknown), false, 0),
        Some(FailureTaxonomy::F5WitnessMiss)
    );
    assert_eq!(
        classify_outcome(Some(ErrorCode::ConsentRequired), None, false, 0),
        Some(FailureTaxonomy::F6AgentReasoning)
    );
    assert_eq!(
        classify_outcome(None, Some(ActionStatus::Verified), false, 0),
        None
    );

    let mut rec = FlightRecorder::new(FlightConfig {
        enabled: true,
        max_events: 16,
        output_dir: None,
    });
    let all = [
        FailureTaxonomy::F1ChannelBlind,
        FailureTaxonomy::F2IdentityDrift,
        FailureTaxonomy::F3BudgetDroppedTarget,
        FailureTaxonomy::F4ActionNoop,
        FailureTaxonomy::F5WitnessMiss,
        FailureTaxonomy::F6AgentReasoning,
    ];
    for (i, tax) in all.iter().enumerate() {
        rec.record_event(
            1000 + i as u64,
            "op",
            Some(*tax),
            None,
            tax.as_str(),
            json!({ "idx": i }),
        );
    }

    let counts = rec.taxonomy_counts();
    assert_eq!(counts.len(), 6);
    for tax in all {
        assert_eq!(counts.get(tax.as_str()), Some(&1));
    }
}

#[test]
fn flight_export_zip_redacts_secrets_cards_passwords_images_and_whitelists_env() {
    let mut rec = FlightRecorder::new(FlightConfig {
        enabled: true,
        max_events: 16,
        output_dir: None,
    });

    rec.record_tree_pair(
        10_000,
        0x1234,
        "snap_1_1234",
        sample_raw_node_with_secrets(),
        "win=\"App\u{202E}Title\" card=4111-1111-1111-1111",
    );

    rec.record_event(
        10_001,
        "inspect_visual",
        Some(FailureTaxonomy::F1ChannelBlind),
        Some(ErrorCode::ActionUnsupported),
        "failed with sk-test1234567890abcdefghijklmnop and 4111-1111-1111-1111",
        json!({
            "image_b64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB",
            "password": "plain_password_val",
            "PASSWD": "upper_passwd_val",
            "client_secret": "very_secret_val",
            "Api_Key": "my_api_key_val",
            "auth_token": "my_bearer_token_val",
            "nested": {
                "note": "hello\u{202E} sk-test1234567890abcdefghijklmnop 4111-1111-1111-1111"
            }
        }),
    );

    let tmp_dir = std::env::temp_dir().join(format!("wp_flight_test_{}", std::process::id()));
    let zip_path = tmp_dir.join("bundle.zip");
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let env_meta = FlightEnvMeta {
        version: "1.0.0".into(),
        os: "windows".into(),
        arch: "x86_64".into(),
        policy_profile: "standard".into(),
        daemon_pid: 4242,
        worker_pid: Some(4343),
        dpi_awareness: "per_monitor_aware_v2".into(),
    };
    let receipt = rec.export_zip(&zip_path, &env_meta).unwrap();
    assert!(receipt.enabled);
    assert_eq!(receipt.events_count, 1);
    assert!(receipt.bytes_written > 100);

    let raw_zip = std::fs::read(&zip_path).unwrap();
    let raw_lossy = String::from_utf8_lossy(&raw_zip);
    for forbidden in [
        "sk-test1234567890abcdefghijklmnop",
        "4111-1111-1111-1111",
        "SuperSecretPassword999",
        "Hunter2SecretValue",
        "iVBORw0KGgo",
        "plain_password_val",
        "upper_passwd_val",
        "very_secret_val",
        "my_api_key_val",
        "my_bearer_token_val",
        "\u{202E}",
    ] {
        assert!(
            !raw_lossy.contains(forbidden),
            "forbidden substring '{forbidden}' leaked into zip bytes"
        );
    }

    let entries = parse_stored_zip_entries(&raw_zip);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec!["manifest.json", "env.json", "trace.jsonl", "tree_pair.json"]
    );

    let manifest: Value = serde_json::from_slice(&entries[0].1).unwrap();
    assert_eq!(manifest["version"], "1.0.0");
    assert_eq!(manifest["event_count"], 1);
    assert_eq!(manifest["redacted"], true);
    assert_eq!(manifest["taxonomy_counts"]["f1_channel_blind"], 1);

    let env_val: Value = serde_json::from_slice(&entries[1].1).unwrap();
    let env_keys: BTreeSet<&str> = env_val
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    let expected_keys: BTreeSet<&str> = [
        "version",
        "os",
        "arch",
        "policy_profile",
        "daemon_pid",
        "worker_pid",
        "dpi_awareness",
    ]
    .into_iter()
    .collect();
    assert_eq!(env_keys, expected_keys);

    let trace_str = std::str::from_utf8(&entries[2].1).unwrap();
    assert!(trace_str.contains(REDACTED_SECRET));
    assert!(trace_str.contains(REDACTED_CARD));
    assert!(trace_str.contains(REDACTED_IMAGE_OMITTED));

    let tree_str = std::str::from_utf8(&entries[3].1).unwrap();
    assert!(tree_str.contains(REDACTED_PASSWORD));
    assert!(tree_str.contains(REDACTED_SECRET));
    assert!(tree_str.contains(REDACTED_CARD));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn flight_ring_buffer_auto_export_naming_and_protocol_roundtrip() {
    let mut rec = FlightRecorder::new(FlightConfig {
        enabled: true,
        max_events: 2,
        output_dir: Some("C:\\flights".into()),
    });
    let s1 = rec
        .record_event(100, "act", None, None, "one", json!({}))
        .unwrap();
    let s2 = rec
        .record_event(100, "act", None, None, "two", json!({}))
        .unwrap();
    let s3 = rec
        .record_event(100, "act", None, None, "three", json!({}))
        .unwrap();
    assert_eq!((s1, s2, s3), (1, 2, 3));
    assert_eq!(rec.events_count(), 2);

    let p1 = rec
        .build_auto_export_path(100, s1, "TargetOccluded")
        .unwrap();
    let p2 = rec
        .build_auto_export_path(100, s2, "TargetOccluded")
        .unwrap();
    assert_ne!(p1, p2);
    assert!(p1
        .to_string_lossy()
        .ends_with("100_000001_TargetOccluded.zip"));
    assert!(p2
        .to_string_lossy()
        .ends_with("100_000002_TargetOccluded.zip"));

    let mut ch_val = json!({
        "rows": ["ok", "secret_sk=sk-test1234567890abcdefghijklmnop"],
        "api_key": "leaked_key"
    });
    sanitize_json_value(&mut ch_val);
    assert_eq!(ch_val["api_key"], REDACTED_SECRET);
    assert_eq!(ch_val["rows"][1], "secret_sk=[REDACTED:SECRET]");

    let receipt = FlightRecordReceipt {
        enabled: true,
        events_count: 2,
        taxonomy_counts: rec.taxonomy_counts(),
        exported_path: Some("out.zip".into()),
        bytes_written: 512,
    };
    let back: FlightRecordReceipt =
        serde_json::from_str(&serde_json::to_string(&receipt).unwrap()).unwrap();
    assert_eq!(back, receipt);

    let act_back: FlightRecordAction =
        serde_json::from_str(&serde_json::to_string(&FlightRecordAction::Export).unwrap()).unwrap();
    assert_eq!(act_back, FlightRecordAction::Export);

    let empty_zip = build_stored_zip(&[("empty.txt", b"")]).unwrap();
    let parsed = parse_stored_zip_entries(&empty_zip);
    assert_eq!(parsed, vec![("empty.txt".to_string(), Vec::new())]);
}
