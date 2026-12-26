use wp_core::error::{ActionStatus, ErrorCode, ErrorDisposition};
use wp_core::evidence::Evidence;
use wp_core::identity::{is_destructive_label, ElementFingerprint, RefRegistry};
use wp_core::journal::{IdempotencyJournal, JournalCheck};
use wp_core::pack::{
    compute_uia_quality_score, count_raw_nodes, filter_nodes, fold_and_assign_refs, pack_compact,
    truncate_utf8,
};
use wp_core::protocol::{
    ActRequest, ActionKind, ActionReceipt, BudgetConfig, DaemonRequest, QueryFilter, RawNode, Rect,
    WindowTarget, WorkerRequest, WorkerResponse,
};

fn raw_ctrl(
    role: &str,
    name: &str,
    aid: &str,
    rid: Vec<i32>,
    focusable: bool,
    rect: Rect,
) -> RawNode {
    RawNode {
        runtime_id: if rid.is_empty() {
            Evidence::Absent
        } else {
            Evidence::Known(rid)
        },
        role: role.into(),
        name: Evidence::from_string(name.into()),
        automation_id: Evidence::from_string(aid.into()),
        class_name: Evidence::Known("TestClass".into()),
        value: Evidence::Absent,
        toggle_state: Evidence::Absent,
        is_enabled: Evidence::Known(true),
        is_offscreen: Evidence::Known(false),
        is_focusable: Evidence::Known(focusable),
        is_password: Evidence::Known(false),
        rect,
        children: vec![],
    }
}

#[test]
fn evidence_known_absent_unknown_variants_never_collapse() {
    let k = Evidence::from_string("Submit".into());
    let a = Evidence::from_string("   ".into());
    let u: Evidence<String> = Evidence::unknown("E_ACCESSDENIED");

    assert!(k.is_known());
    assert_eq!(k.as_str(), "Submit");
    assert!(a.is_absent());
    assert_eq!(a.as_str(), "");
    assert!(u.is_unknown());
    assert_ne!(a, u);
}

#[test]
fn evidence_serde_roundtrip_preserves_unknown_reason() {
    let ev: Evidence<String> = Evidence::unknown("COM_TIMEOUT_500MS");
    let json = serde_json::to_string(&ev).unwrap();
    assert!(json.contains("unknown"));
    assert!(json.contains("COM_TIMEOUT_500MS"));
    let back: Evidence<String> = serde_json::from_str(&json).unwrap();
    assert_eq!(ev, back);
}

#[test]
fn error_dispositions_match_machine_contract() {
    assert_eq!(
        ErrorCode::RefTombstoned.default_disposition(),
        ErrorDisposition::ReobserveRequired
    );
    assert_eq!(
        ErrorCode::DestructiveRebindForbidden.default_disposition(),
        ErrorDisposition::InspectBeforeRetry
    );
    assert_eq!(
        ErrorCode::IdempotencyKeyConflict.default_disposition(),
        ErrorDisposition::InspectBeforeRetry
    );
    assert_eq!(
        ErrorCode::UserTakeoverActive.default_disposition(),
        ErrorDisposition::UserTakeover
    );
    assert_eq!(
        ErrorCode::ActionUnsupported.default_disposition(),
        ErrorDisposition::FallbackVisual
    );
}

#[test]
fn ref_registry_allocates_monotonic_non_recycled_ids() {
    let mut reg = RefRegistry::new();
    assert_eq!(reg.alloc_ref_id(), "e1");
    assert_eq!(reg.alloc_ref_id(), "e2");
    assert_eq!(reg.alloc_ref_id(), "e3");
}

#[test]
fn ref_registry_tombstones_previous_epoch_and_refuses_stale_ref() {
    let mut reg = RefRegistry::new();
    let root1 = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    let nodes1 = fold_and_assign_refs(&root1, &mut reg);
    let old_ref = nodes1[0].ref_id.clone();
    reg.commit_snapshot(0x100, nodes1);
    assert!(reg.resolve(&old_ref).is_ok());

    let nodes2 = fold_and_assign_refs(&root1, &mut reg);
    let new_ref = nodes2[0].ref_id.clone();
    assert_ne!(old_ref, new_ref);
    reg.commit_snapshot(0x100, nodes2);

    let err = reg.resolve(&old_ref).unwrap_err();
    assert_eq!(err.code, ErrorCode::RefTombstoned);
    assert_eq!(err.disposition, ErrorDisposition::ReobserveRequired);
    assert!(reg.resolve(&new_ref).is_ok());
}

#[test]
fn ref_registry_refuses_unknown_ref() {
    let reg = RefRegistry::new();
    let err = reg.resolve("e999").unwrap_err();
    assert_eq!(err.code, ErrorCode::RefNotFound);
}

#[test]
fn ref_registry_tier1_exact_runtime_id_matches_uniquely() {
    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "App",
        "",
        vec![42, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root.children.push(raw_ctrl(
        "button",
        "Delete",
        "btnDel",
        vec![42, 99],
        true,
        Rect {
            left: 10,
            top: 10,
            right: 110,
            bottom: 50,
        },
    ));
    let nodes = fold_and_assign_refs(&root, &mut reg);
    let btn_ref = nodes[1].ref_id.clone();
    reg.commit_snapshot(0x100, nodes);
    let bound = reg.resolve(&btn_ref).unwrap().clone();

    let fresh = fold_and_assign_refs(&root, &mut reg);
    let matched = RefRegistry::match_fresh(&bound, &fresh).unwrap();
    assert_eq!(
        matched.fingerprint.runtime_id,
        Evidence::Known(vec![42, 99])
    );
}

#[test]
fn ref_registry_forbids_silent_rebind_on_destructive_english_label() {
    let mut reg = RefRegistry::new();
    let mut root1 = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root1.children.push(raw_ctrl(
        "button",
        "Delete Account",
        "btnDelete",
        vec![1, 10],
        true,
        Rect {
            left: 10,
            top: 10,
            right: 120,
            bottom: 50,
        },
    ));
    let nodes1 = fold_and_assign_refs(&root1, &mut reg);
    let del_ref = nodes1[1].ref_id.clone();
    reg.commit_snapshot(0x100, nodes1);
    let bound = reg.resolve(&del_ref).unwrap().clone();
    assert!(bound.is_destructive);

    // Same button recreated with a DIFFERENT RuntimeId -> must NOT silently re-bind!
    let mut root2 = root1.clone();
    root2.children[0].runtime_id = Evidence::Known(vec![1, 20]);
    let fresh = fold_and_assign_refs(&root2, &mut reg);
    let err = RefRegistry::match_fresh(&bound, &fresh).unwrap_err();
    assert_eq!(err.code, ErrorCode::DestructiveRebindForbidden);
}

#[test]
fn ref_registry_forbids_silent_rebind_on_destructive_chinese_label() {
    assert!(is_destructive_label(
        &Evidence::Known("立即支付 ¥99".into()),
        &Evidence::Absent
    ));
    assert!(is_destructive_label(
        &Evidence::Known("发送消息".into()),
        &Evidence::Absent
    ));
    assert!(!is_destructive_label(
        &Evidence::Known("保存草稿".into()),
        &Evidence::Known("btnSave".into())
    ));
}

#[test]
fn ref_registry_refuses_ambiguous_duplicate_candidates() {
    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root.children.push(raw_ctrl(
        "button",
        "Apply",
        "btnApply",
        vec![1, 10],
        true,
        Rect {
            left: 20,
            top: 20,
            right: 120,
            bottom: 60,
        },
    ));
    let nodes1 = fold_and_assign_refs(&root, &mut reg);
    let target_ref = nodes1[1].ref_id.clone();
    reg.commit_snapshot(0x100, nodes1);
    let bound = reg.resolve(&target_ref).unwrap().clone();

    // Fresh tree has TWO identical non-destructive "Apply" buttons with new RuntimeIds.
    let mut root2 = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root2.children.push(raw_ctrl(
        "button",
        "Apply",
        "btnApply",
        vec![1, 50],
        true,
        Rect {
            left: 22,
            top: 22,
            right: 122,
            bottom: 62,
        },
    ));
    root2.children.push(raw_ctrl(
        "button",
        "Apply",
        "btnApply",
        vec![1, 51],
        true,
        Rect {
            left: 24,
            top: 24,
            right: 124,
            bottom: 64,
        },
    ));
    let fresh = fold_and_assign_refs(&root2, &mut reg);
    let err = RefRegistry::match_fresh(&bound, &fresh).unwrap_err();
    assert_eq!(err.code, ErrorCode::TargetAmbiguous);
}

#[test]
fn ref_registry_rebinds_non_destructive_unique_automation_id() {
    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root.children.push(raw_ctrl(
        "button",
        "Save Draft",
        "btnSaveDraft",
        vec![1, 10],
        true,
        Rect {
            left: 20,
            top: 20,
            right: 120,
            bottom: 60,
        },
    ));
    let nodes1 = fold_and_assign_refs(&root, &mut reg);
    let target_ref = nodes1[1].ref_id.clone();
    reg.commit_snapshot(0x100, nodes1);
    let bound = reg.resolve(&target_ref).unwrap().clone();

    let mut root2 = root.clone();
    root2.children[0].runtime_id = Evidence::Known(vec![1, 77]);
    let fresh = fold_and_assign_refs(&root2, &mut reg);
    let matched = RefRegistry::match_fresh(&bound, &fresh).unwrap();
    assert_eq!(matched.automation_id.as_str(), "btnSaveDraft");
}

#[test]
fn pack_folds_anonymous_wrappers_and_preserves_children() {
    let mut reg = RefRegistry::new();
    let mut wrapper = raw_ctrl(
        "pane",
        "",
        "",
        vec![],
        false,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    wrapper.children.push(raw_ctrl(
        "button",
        "OK",
        "btnOk",
        vec![1, 2],
        true,
        Rect {
            left: 10,
            top: 10,
            right: 90,
            bottom: 40,
        },
    ));
    let mut root = raw_ctrl(
        "window",
        "Dialog",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root.children.push(wrapper);

    assert_eq!(count_raw_nodes(&root), 3);
    let flat = fold_and_assign_refs(&root, &mut reg);
    assert_eq!(flat.len(), 2);
    assert_eq!(flat[1].name.as_str(), "OK");
    assert_eq!(flat[1].depth, 1);
}

#[test]
fn pack_enforces_hard_utf8_byte_and_node_caps_with_chinese_text() {
    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "测试窗口",
        "",
        vec![1, 0],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 1200,
            bottom: 800,
        },
    );
    for i in 0..100 {
        root.children.push(raw_ctrl(
            "button",
            &format!("中文操作按钮名称_{i}"),
            &format!("btn_{i}"),
            vec![1, i + 1],
            true,
            Rect {
                left: 10,
                top: i * 30,
                right: 200,
                bottom: i * 30 + 25,
            },
        ));
    }
    let flat = fold_and_assign_refs(&root, &mut reg);
    let cfg = BudgetConfig {
        max_bytes: 1024,
        max_nodes: 40,
        ..BudgetConfig::default()
    };
    let packed = pack_compact("win: 测试窗口", &flat, &cfg);
    assert!(packed.bytes_used <= cfg.max_bytes);
    assert!(packed.nodes_emitted <= cfg.max_nodes);
    assert!(packed.nodes_truncated > 0);
}

#[test]
fn pack_redacts_password_fields_in_text_and_fingerprint() {
    let mut reg = RefRegistry::new();
    let mut pwd = raw_ctrl(
        "edit",
        "MySecretPassword_999!",
        "txtPwd",
        vec![1, 5],
        true,
        Rect {
            left: 10,
            top: 10,
            right: 200,
            bottom: 40,
        },
    );
    pwd.is_password = Evidence::Known(true);
    let mut root = raw_ctrl(
        "window",
        "Login",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 600,
            bottom: 400,
        },
    );
    root.children.push(pwd);

    let flat = fold_and_assign_refs(&root, &mut reg);
    assert_eq!(flat[1].name.as_str(), "[REDACTED:PASSWORD]");
    assert_eq!(flat[1].fingerprint.name.as_str(), "[REDACTED:PASSWORD]");
    let packed = pack_compact("win: Login", &flat, &BudgetConfig::default());
    assert!(!packed.text.contains("MySecretPassword_999!"));
    assert!(packed.text.contains("[REDACTED:PASSWORD]"));
}

#[test]
fn pack_truncate_utf8_never_splits_multibyte_char() {
    let s = "你好世界WinPercept";
    for limit in 0..=s.len() {
        let t = truncate_utf8(s, limit);
        assert!(t.len() <= limit);
        assert!(std::str::from_utf8(t.as_bytes()).is_ok());
    }
}

#[test]
fn quality_score_flags_weixin_qt_focusable_panes_below_threshold() {
    let mut reg = RefRegistry::new();
    let win_rect = Rect {
        left: 616,
        top: 328,
        right: 2054,
        bottom: 1406,
    };
    let mut root = raw_ctrl("window", "微信", "", vec![1, 1], true, win_rect);
    root.children.push(raw_ctrl(
        "pane",
        "MMUIRenderSubWindowHW",
        "",
        vec![1, 2],
        true,
        Rect {
            left: 627,
            top: 328,
            right: 2043,
            bottom: 1395,
        },
    ));
    let flat = fold_and_assign_refs(&root, &mut reg);
    let score = compute_uia_quality_score(win_rect, &flat, false);
    assert!(score < BudgetConfig::default().quality_threshold);
}

#[test]
fn quality_score_excludes_titlebar_chrome_on_opaque_canvas() {
    let mut reg = RefRegistry::new();
    let win_rect = Rect {
        left: 160,
        top: 140,
        right: 942,
        bottom: 716,
    };
    let mut root = raw_ctrl("window", "Opaque Canvas", "", vec![1, 1], true, win_rect);
    root.children.push(raw_ctrl(
        "pane",
        "",
        "opaqueCanvas",
        vec![1, 2],
        true,
        Rect {
            left: 191,
            top: 205,
            right: 911,
            bottom: 685,
        },
    ));
    let mut tb = raw_ctrl(
        "titlebar",
        "",
        "",
        vec![1, 3],
        true,
        Rect {
            left: 195,
            top: 143,
            right: 931,
            bottom: 185,
        },
    );
    tb.children.push(raw_ctrl(
        "button",
        "最小化",
        "",
        vec![1, 4],
        false,
        Rect {
            left: 720,
            top: 141,
            right: 791,
            bottom: 185,
        },
    ));
    tb.children.push(raw_ctrl(
        "button",
        "最大化",
        "",
        vec![1, 5],
        false,
        Rect {
            left: 791,
            top: 141,
            right: 861,
            bottom: 185,
        },
    ));
    tb.children.push(raw_ctrl(
        "button",
        "关闭",
        "",
        vec![1, 6],
        false,
        Rect {
            left: 861,
            top: 141,
            right: 932,
            bottom: 185,
        },
    ));
    root.children.push(tb);

    let flat = fold_and_assign_refs(&root, &mut reg);
    let score = compute_uia_quality_score(win_rect, &flat, false);
    assert!(score < BudgetConfig::default().quality_threshold);
}

#[test]
fn quality_score_passes_real_client_controls() {
    let mut reg = RefRegistry::new();
    let win_rect = Rect {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };
    let mut root = raw_ctrl("window", "Form", "", vec![1, 1], true, win_rect);
    for i in 0..4 {
        root.children.push(raw_ctrl(
            "button",
            &format!("Btn{i}"),
            &format!("b{i}"),
            vec![1, i + 2],
            true,
            Rect {
                left: 20 + i * 100,
                top: 100,
                right: 100 + i * 100,
                bottom: 140,
            },
        ));
    }
    let flat = fold_and_assign_refs(&root, &mut reg);
    let score = compute_uia_quality_score(win_rect, &flat, false);
    assert!(score >= BudgetConfig::default().quality_threshold);
}

#[test]
fn query_filter_matches_role_name_automation_id_and_interactive_only() {
    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root.children.push(raw_ctrl(
        "button",
        "Save Draft",
        "btnSave",
        vec![1, 2],
        true,
        Rect {
            left: 20,
            top: 20,
            right: 120,
            bottom: 50,
        },
    ));
    root.children.push(raw_ctrl(
        "text",
        "Save status label",
        "lblSave",
        vec![1, 3],
        false,
        Rect {
            left: 20,
            top: 60,
            right: 200,
            bottom: 80,
        },
    ));
    let flat = fold_and_assign_refs(&root, &mut reg);

    let hits = filter_nodes(
        &flat,
        &QueryFilter {
            role: Some("button".into()),
            name_contains: Some("save".into()),
            automation_id: Some("btnSave".into()),
            interactive_only: true,
            limit: Some(10),
        },
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].automation_id.as_str(), "btnSave");
}

#[test]
fn sqlite_journal_replays_identical_request_as_idempotent_replay() {
    let journal = IdempotencyJournal::open_in_memory().unwrap();
    let req = ActRequest {
        ref_id: "e5".into(),
        action: ActionKind::Click,
        idempotency_key: Some("op-1001".into()),
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    };
    let hash = IdempotencyJournal::compute_request_hash(&req);
    assert!(matches!(
        journal.check("op-1001", &hash).unwrap(),
        JournalCheck::Proceed
    ));

    let receipt = ActionReceipt {
        status: ActionStatus::Verified,
        ref_id: "e5".into(),
        epoch: 1,
        channel: "uia_invoke".into(),
        detail: "invoked".into(),
        error: None,
        witness: None,
        delta_compact: None,
    };
    journal.record("op-1001", &hash, &receipt).unwrap();

    match journal.check("op-1001", &hash).unwrap() {
        JournalCheck::Replay(replayed) => {
            assert_eq!(replayed.status, ActionStatus::IdempotentReplay);
            assert_eq!(replayed.ref_id, "e5");
        }
        JournalCheck::Proceed => panic!("expected replay"),
    }
}

#[test]
fn sqlite_journal_rejects_same_key_with_different_request_hash() {
    let journal = IdempotencyJournal::open_in_memory().unwrap();
    let req1 = ActRequest {
        ref_id: "e5".into(),
        action: ActionKind::Click,
        idempotency_key: Some("op-dup".into()),
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    };
    let req2 = ActRequest {
        ref_id: "e6".into(),
        action: ActionKind::Click,
        idempotency_key: Some("op-dup".into()),
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    };
    let h1 = IdempotencyJournal::compute_request_hash(&req1);
    let h2 = IdempotencyJournal::compute_request_hash(&req2);
    assert_ne!(h1, h2);

    let receipt = ActionReceipt {
        status: ActionStatus::Verified,
        ref_id: "e5".into(),
        epoch: 1,
        channel: "uia_invoke".into(),
        detail: "ok".into(),
        error: None,
        witness: None,
        delta_compact: None,
    };
    journal.record("op-dup", &h1, &receipt).unwrap();

    let err = journal.check("op-dup", &h2).unwrap_err();
    assert_eq!(err.code, ErrorCode::IdempotencyKeyConflict);
    assert_eq!(err.disposition, ErrorDisposition::InspectBeforeRetry);
}

#[test]
fn sqlite_journal_persists_across_reopen_in_wal_mode() {
    let tmp =
        std::env::temp_dir().join(format!("winpercept_journal_test_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&tmp);

    let req = ActRequest {
        ref_id: "e9".into(),
        action: ActionKind::SetValue {
            text: "hello".into(),
        },
        idempotency_key: Some("persist-key".into()),
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    };
    let hash = IdempotencyJournal::compute_request_hash(&req);

    {
        let j1 = IdempotencyJournal::open(&tmp).unwrap();
        let receipt = ActionReceipt {
            status: ActionStatus::AcceptedUnverified,
            ref_id: "e9".into(),
            epoch: 2,
            channel: "uia_value".into(),
            detail: "set".into(),
            error: None,
            witness: None,
            delta_compact: None,
        };
        j1.record("persist-key", &hash, &receipt).unwrap();
        assert_eq!(j1.count(), 1);
    }

    {
        let j2 = IdempotencyJournal::open(&tmp).unwrap();
        assert_eq!(j2.count(), 1);
        match j2.check("persist-key", &hash).unwrap() {
            JournalCheck::Replay(r) => assert_eq!(r.status, ActionStatus::IdempotentReplay),
            JournalCheck::Proceed => panic!("expected persisted replay across reopen"),
        }
    }

    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(tmp.with_extension("db-wal"));
    let _ = std::fs::remove_file(tmp.with_extension("db-shm"));
}

#[test]
fn worker_and_daemon_protocol_serde_roundtrip() {
    use wp_core::protocol::ObserveMode;
    let wreq = WorkerRequest::ExecuteAction {
        hwnd: 0x1234,
        fingerprint: ElementFingerprint {
            runtime_id: Evidence::Known(vec![42, 7]),
            automation_id: Evidence::Known("btnSave".into()),
            role: "button".into(),
            name: Evidence::Known("Save".into()),
            path: "0/button[0]".into(),
            rect: Rect {
                left: 10,
                top: 20,
                right: 110,
                bottom: 60,
            },
        },
        action: ActionKind::Click,
        allow_pointer_fallback: false,
        settle_ms: Some(350),
        expect: None,
        force_pointer: false,
    };
    let json = serde_json::to_string(&wreq).unwrap();
    let back: WorkerRequest = serde_json::from_str(&json).unwrap();
    assert!(matches!(
        back,
        WorkerRequest::ExecuteAction { hwnd: 0x1234, .. }
    ));

    let wres = WorkerResponse::ActionExecuted {
        channel: "uia_invoke".into(),
        verified_by_readback: true,
        detail: "ok".into(),
        witness: None,
    };
    let rjson = serde_json::to_string(&wres).unwrap();
    let rback: WorkerResponse = serde_json::from_str(&rjson).unwrap();
    assert!(matches!(
        rback,
        WorkerResponse::ActionExecuted {
            verified_by_readback: true,
            ..
        }
    ));

    let dreq = DaemonRequest::Observe {
        target: WindowTarget::TitleContains("Trap Fixture".into()),
        max_bytes: Some(2048),
        max_nodes: Some(20),
        mode: ObserveMode::Full,
    };
    let djson = serde_json::to_string(&dreq).unwrap();
    let dback: DaemonRequest = serde_json::from_str(&djson).unwrap();
    assert!(matches!(dback, DaemonRequest::Observe { .. }));
}

// --- Phase 2 (M1) Contract Tests ---

#[test]
fn phase2_error_dispositions_match_contract() {
    assert_eq!(
        ErrorCode::ControlDisabled.default_disposition(),
        ErrorDisposition::InspectBeforeRetry
    );
    assert_eq!(
        ErrorCode::ControlReadOnly.default_disposition(),
        ErrorDisposition::InspectBeforeRetry
    );
    assert_eq!(
        ErrorCode::ZeroBounds.default_disposition(),
        ErrorDisposition::ReobserveRequired
    );
    assert_eq!(
        ErrorCode::TargetMutated.default_disposition(),
        ErrorDisposition::ReobserveRequired
    );
    assert_eq!(
        ErrorCode::TargetUnstable.default_disposition(),
        ErrorDisposition::ReobserveRequired
    );
    assert_eq!(
        ErrorCode::PolicyDenied.default_disposition(),
        ErrorDisposition::NeedUserApproval
    );
    assert_eq!(
        ErrorCode::ConsentRequired.default_disposition(),
        ErrorDisposition::NeedUserApproval
    );
    assert_eq!(
        ErrorCode::PrivacyAppBlocked.default_disposition(),
        ErrorDisposition::NeedUserApproval
    );
}

#[test]
fn config_loads_workspace_toml_and_rejects_malformed_toml() {
    use wp_core::config::RuntimeConfig;
    use wp_core::policy::PolicyProfile;

    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg_dir = manifest_dir.join("../../config");
    let cfg = RuntimeConfig::load_from_dir(&cfg_dir).unwrap();
    assert_eq!(cfg.observe.max_bytes, 4096);
    assert_eq!(cfg.diff.max_bytes, 1200);
    assert_eq!(cfg.diff.max_nodes, 20);
    assert_eq!(cfg.profile, PolicyProfile::Standard);
    assert!(cfg.safety.require_consent_on_destructive);
    assert!(!cfg.safety.allow_pointer_fallback_default);
    assert_eq!(cfg.takeover.raw_input_window_ms, 250);
    assert_eq!(cfg.takeover.raw_input_threshold_units, 40);
    assert!(cfg.pii_deny_apps.iter().any(|p| p == "KeePass.exe"));
    assert!(cfg
        .risk_blocked
        .process_names
        .iter()
        .any(|p| p == "regedit.exe"));

    let mut bad = RuntimeConfig::default();
    let err = bad
        .parse_policy_toml("[policy]\nprofile = \"unknown_profile\"")
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);

    let err2 = bad
        .parse_budget_toml("[observe]\nmax_bytes = \"not_a_num\"")
        .unwrap_err();
    assert_eq!(err2.code, ErrorCode::InvalidRequest);
}

#[test]
fn redact_strips_bidi_and_scrubs_secrets_and_luhn_cards() {
    use wp_core::protocol::WindowSummary;
    use wp_core::redact::{
        passes_luhn, redact_raw_node, redact_window_summary, scrub_secrets, strip_invisible_chars,
    };

    // Bidi / zero-width spoofing stripped
    let spoofed = "Hello\u{202E}World\u{200B}!";
    assert_eq!(strip_invisible_chars(spoofed), "HelloWorld!");

    // Synthetic secrets scrubbed
    let sk = "key sk-test1234567890abcdefghijklmnop here";
    assert_eq!(scrub_secrets(sk), "key [REDACTED:SECRET] here");

    let gh = "ghp_1234567890abcdefghijklmnopqrstuv";
    assert_eq!(scrub_secrets(gh), "[REDACTED:SECRET]");

    let pat = "github_pat_1234567890abcdefghijklmnopqrstuv";
    assert_eq!(scrub_secrets(pat), "[REDACTED:SECRET]");

    let aws = "AKIA1234567890ABCDEF";
    assert_eq!(scrub_secrets(aws), "[REDACTED:SECRET]");

    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signaturepart12345";
    assert_eq!(scrub_secrets(jwt), "[REDACTED:SECRET]");

    let bearer = "Auth: Bearer abcdef1234567890_token_xyz";
    assert_eq!(scrub_secrets(bearer), "Auth: Bearer [REDACTED:SECRET]");

    let inline = "url?api_key=mysecretvalue123&ok=1 password=hunter2pass";
    let out = scrub_secrets(inline);
    assert!(!out.contains("mysecretvalue123"));
    assert!(!out.contains("hunter2pass"));
    assert!(out.contains("api_key=[REDACTED:SECRET]"));
    assert!(out.contains("password=[REDACTED:SECRET]"));

    // Luhn cards scrubbed, non-Luhn / hex / geometry untouched
    assert!(passes_luhn(&[
        4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1
    ]));
    assert!(!passes_luhn(&[
        4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2
    ]));

    let card_msg = "Card 4111-1111-1111-1111 and 4111 1111 1111 1111";
    assert_eq!(
        scrub_secrets(card_msg),
        "Card [REDACTED:CARD] and [REDACTED:CARD]"
    );

    let safe_nums = "hwnd=0x4111111111111111 @10,20,4111x1111 rid=42,41111111111111111";
    let safe_out = scrub_secrets(safe_nums);
    assert!(safe_out.contains("0x4111111111111111"));
    assert!(safe_out.contains("@10,20,4111x1111"));

    // Layer 1 + Layer 3 on RawNode
    let mut root = raw_ctrl(
        "window",
        "Bearer abcdef1234567890_token_xyz",
        "",
        vec![1, 1],
        true,
        Rect::default(),
    );
    let mut pwd = raw_ctrl(
        "edit",
        "secretName",
        "txtPwd",
        vec![1, 2],
        true,
        Rect::default(),
    );
    pwd.is_password = Evidence::Known(true);
    pwd.value = Evidence::Known("SuperSecret_999!".into());
    root.children.push(pwd);
    redact_raw_node(&mut root);
    assert_eq!(root.name.as_str(), "Bearer [REDACTED:SECRET]");
    assert_eq!(root.children[0].name.as_str(), "[REDACTED:PASSWORD]");
    assert_eq!(root.children[0].value.as_str(), "[REDACTED:PASSWORD]");

    // Layer 2 WindowSummary
    let mut ws = WindowSummary {
        hwnd: 1,
        pid: 2,
        process_name: "KeePass.exe".into(),
        title: "Vault - sk-test1234567890abcdefghijklmnop".into(),
        class_name: "Window".into(),
        dpi: 96,
        awareness: "pmv2".into(),
        rect: Rect::default(),
        is_foreground: false,
    };
    redact_window_summary(&mut ws, true);
    assert_eq!(ws.title, "[REDACTED:SENSITIVE_APP]");
}

#[test]
fn policy_enforces_4_tier_rules_and_consent_scope() {
    use wp_core::config::RuntimeConfig;
    use wp_core::policy::{PolicyDecision, PolicyEngine, PolicyProfile};

    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root.children.push(raw_ctrl(
        "button",
        "Save",
        "btnSave",
        vec![1, 2],
        true,
        Rect {
            left: 10,
            top: 10,
            right: 90,
            bottom: 40,
        },
    ));
    root.children.push(raw_ctrl(
        "button",
        "Delete",
        "btnDelete",
        vec![1, 3],
        true,
        Rect {
            left: 100,
            top: 10,
            right: 190,
            bottom: 40,
        },
    ));
    let nodes = fold_and_assign_refs(&root, &mut reg);
    let save_ref = nodes[1].ref_id.clone();
    let del_ref = nodes[2].ref_id.clone();
    let (_, snap_id) = reg.commit_snapshot(0x500, nodes);
    let save_bound = reg.resolve(&save_ref).unwrap().clone();
    let del_bound = reg.resolve(&del_ref).unwrap().clone();

    // 1. Standard profile
    let std_cfg = RuntimeConfig::default();
    let std_policy = PolicyEngine::from_config(&std_cfg);

    // Privacy deny-list blocked across ALL profiles
    for profile in [
        PolicyProfile::Readonly,
        PolicyProfile::Standard,
        PolicyProfile::VmSandbox,
    ] {
        let mut c = RuntimeConfig::default();
        c.profile = profile;
        let pe = PolicyEngine::from_config(&c);
        let d_read = pe.evaluate_read("KeePass.exe", "My Vault");
        assert!(
            matches!(d_read, PolicyDecision::Deny(ref e) if e.code == ErrorCode::PrivacyAppBlocked)
        );
        let d_act = pe.evaluate_act(
            "1Password.exe",
            "1Password",
            &snap_id,
            &save_bound,
            &ActionKind::Click,
            None,
        );
        assert!(
            matches!(d_act, PolicyDecision::Deny(ref e) if e.code == ErrorCode::PrivacyAppBlocked)
        );
    }

    // Tier 3 blocked in Standard & Readonly, allowed in VmSandbox
    let d_uac_std = std_policy.evaluate_read("CredentialUIBroker.exe", "Windows Security");
    assert!(matches!(d_uac_std, PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied));
    let d_reg_std = std_policy.evaluate_act(
        "notepad.exe",
        "注册表编辑器",
        &snap_id,
        &save_bound,
        &ActionKind::Click,
        None,
    );
    assert!(matches!(d_reg_std, PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied));

    let mut vm_cfg = RuntimeConfig::default();
    vm_cfg.profile = PolicyProfile::VmSandbox;
    let vm_policy = PolicyEngine::from_config(&vm_cfg);
    assert!(vm_policy
        .evaluate_read("regedit.exe", "Registry Editor")
        .is_allowed());
    assert!(vm_policy
        .evaluate_act(
            "app.exe",
            "App",
            &snap_id,
            &del_bound,
            &ActionKind::Click,
            None
        )
        .is_allowed());

    // Readonly denies Tier 1 & Tier 2
    let mut ro_cfg = RuntimeConfig::default();
    ro_cfg.profile = PolicyProfile::Readonly;
    let ro_policy = PolicyEngine::from_config(&ro_cfg);
    assert!(ro_policy.evaluate_read("app.exe", "App").is_allowed());
    let d_ro = ro_policy.evaluate_act(
        "app.exe",
        "App",
        &snap_id,
        &save_bound,
        &ActionKind::Click,
        None,
    );
    assert!(matches!(d_ro, PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied));

    // Standard: Tier 1 allowed without token; Tier 2 requires exact scope token
    assert!(std_policy
        .evaluate_act(
            "app.exe",
            "App",
            &snap_id,
            &save_bound,
            &ActionKind::Click,
            None
        )
        .is_allowed());
    let expected = format!("{snap_id}:{del_ref}:click");
    let d_consent = std_policy.evaluate_act(
        "app.exe",
        "App",
        &snap_id,
        &del_bound,
        &ActionKind::Click,
        None,
    );
    assert_eq!(
        d_consent,
        PolicyDecision::RequireConsent {
            reason: format!("destructive action 'click' on ref '{del_ref}' ('Delete') requires explicit consent token"),
            expected_scope: expected.clone(),
        }
    );
    let err = d_consent.into_result().unwrap_err();
    assert_eq!(err.code, ErrorCode::ConsentRequired);
    assert_eq!(err.disposition, ErrorDisposition::NeedUserApproval);
    assert_eq!(
        err.details.as_deref(),
        Some(format!("expected_consent_token={expected}").as_str())
    );

    // Mismatched token rejected, exact token allowed
    assert!(!std_policy
        .evaluate_act(
            "app.exe",
            "App",
            &snap_id,
            &del_bound,
            &ActionKind::Click,
            Some("wrong")
        )
        .is_allowed());
    assert!(std_policy
        .evaluate_act(
            "app.exe",
            "App",
            &snap_id,
            &del_bound,
            &ActionKind::Click,
            Some(&expected)
        )
        .is_allowed());
}

#[test]
fn takeover_sliding_window_kill_switch_and_modifier_tracker() {
    use std::cell::Cell;
    use wp_core::takeover::{
        ModifierTracker, SlidingMouseWindow, TakeoverCore, TakeoverReason, MOD_LCTRL, VK_CANCEL,
        VK_CONTROL, VK_MENU, VK_PAUSE,
    };

    // Micro-drift inside window below threshold does not trigger; aging out resets sum
    let mut win = SlidingMouseWindow::new(250, 40);
    assert!(!win.record_relative(100, 15, 10)); // 25 <= 40
    assert!(!win.record_relative(400, 15, 10)); // 100ms aged out, sum=25 <= 40
    assert!(win.record_relative(450, 10, 10)); // 25+20=45 > 40 -> trigger

    // Absolute pointer deltas
    let mut abs_win = SlidingMouseWindow::new(250, 40);
    assert!(!abs_win.record_absolute(0, 100, 100));
    assert!(!abs_win.record_absolute(10, 110, 110)); // +20
    assert!(abs_win.record_absolute(20, 130, 120)); // +30 -> 50 > 40

    // Injected Raw Input ignored; physical key/mouse triggers; VK_PAUSE & VK_CANCEL both trigger KillSwitch
    let mut core = TakeoverCore::new(250, 40);
    assert!(core.on_raw_mouse(false, false, 500, 500, 10).is_none());
    assert!(core.on_raw_key(false, 0x41, false).is_none());
    assert!(!core.is_frozen());

    assert_eq!(
        core.on_raw_key(true, VK_CONTROL, false),
        Some(TakeoverReason::PhysicalKeyboard)
    );
    assert_eq!(
        core.on_raw_key(true, VK_MENU, false),
        Some(TakeoverReason::PhysicalKeyboard)
    );
    assert_eq!(
        core.on_raw_key(true, VK_PAUSE, false),
        Some(TakeoverReason::KillSwitch)
    );
    assert_eq!(core.reason, Some(TakeoverReason::KillSwitch));
    core.resume();
    assert!(!core.is_frozen());

    // Ctrl+Alt+Pause translated by Windows to VK_CANCEL (0x03)
    assert_eq!(
        core.on_raw_key(true, VK_CONTROL, false),
        Some(TakeoverReason::PhysicalKeyboard)
    );
    assert_eq!(
        core.on_raw_key(true, VK_MENU, false),
        Some(TakeoverReason::PhysicalKeyboard)
    );
    assert_eq!(
        core.on_raw_key(true, VK_CANCEL, false),
        Some(TakeoverReason::KillSwitch)
    );
    assert_eq!(core.reason, Some(TakeoverReason::KillSwitch));

    // ModifierTracker + RAII ScopedModifier
    let tracker = ModifierTracker::new();
    let released = Cell::new(0u32);
    {
        let _guard = tracker.scoped_with_release(MOD_LCTRL, |bits| released.set(bits));
        assert_eq!(tracker.held_mask(), MOD_LCTRL);
    }
    assert_eq!(tracker.held_mask(), 0);
    assert_eq!(released.get(), MOD_LCTRL);

    let disarmed_cb = Cell::new(false);
    {
        let g = tracker.scoped_with_release(MOD_LCTRL, |_| disarmed_cb.set(true));
        g.disarm();
    }
    assert!(!disarmed_cb.get());
    assert_eq!(tracker.held_mask(), 0);
}

#[test]
fn identity_lru_3_hwnd_cache_and_invalidate_all() {
    let mut reg = RefRegistry::new();
    let mut refs = Vec::new();
    for hwnd in [0x101u64, 0x102, 0x103, 0x104] {
        let mut root = raw_ctrl(
            "window",
            &format!("Win{hwnd:x}"),
            "",
            vec![hwnd as i32, 1],
            true,
            Rect {
                left: 0,
                top: 0,
                right: 400,
                bottom: 300,
            },
        );
        root.children.push(raw_ctrl(
            "button",
            "OK",
            "btnOk",
            vec![hwnd as i32, 2],
            true,
            Rect {
                left: 10,
                top: 10,
                right: 90,
                bottom: 40,
            },
        ));
        let nodes = fold_and_assign_refs(&root, &mut reg);
        refs.push(nodes[1].ref_id.clone());
        reg.commit_snapshot(hwnd, nodes);
    }

    assert_eq!(reg.cached_hwnd_count(), 3);
    assert!(reg.baseline_nodes(0x101).is_none());
    assert!(reg.baseline_nodes(0x102).is_some());
    assert!(reg.baseline_nodes(0x103).is_some());
    assert!(reg.baseline_nodes(0x104).is_some());

    // Evicted 0x101 ref is tombstoned; 0x102..0x104 remain live
    assert_eq!(
        reg.resolve(&refs[0]).unwrap_err().code,
        ErrorCode::RefTombstoned
    );
    assert!(reg.resolve(&refs[1]).is_ok());
    assert!(reg.resolve(&refs[2]).is_ok());
    assert!(reg.resolve(&refs[3]).is_ok());

    reg.invalidate_all();
    assert_eq!(reg.live_count(), 0);
    assert_eq!(reg.cached_hwnd_count(), 0);
    assert_eq!(
        reg.resolve(&refs[1]).unwrap_err().code,
        ErrorCode::RefTombstoned
    );
}

#[test]
fn semantic_diff_preserves_refs_and_auto_resets_above_60_percent() {
    use wp_core::config::DiffBudgetConfig;
    use wp_core::diff::compute_and_commit_diff;

    let mut reg = RefRegistry::new();
    let diff_cfg = DiffBudgetConfig::default();
    let obs_cfg = BudgetConfig::default();

    let mut root1 = raw_ctrl(
        "window",
        "Editor",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    for i in 0..5 {
        root1.children.push(raw_ctrl(
            "button",
            &format!("Item {i}"),
            &format!("btn{i}"),
            vec![1, i + 10],
            true,
            Rect {
                left: 10,
                top: 20 + i * 40,
                right: 120,
                bottom: 50 + i * 40,
            },
        ));
    }

    // First call with no baseline -> full_replaced
    let (_, _, first) = compute_and_commit_diff(
        0x700,
        "win: Editor",
        &root1,
        &mut reg,
        &diff_cfg,
        &obs_cfg,
        &[],
    );
    assert_eq!(first.mode_used, "full_replaced");
    let orig_btn0_ref = first.committed_nodes[1].ref_id.clone();
    let orig_btn1_ref = first.committed_nodes[2].ref_id.clone();

    // Mutate only 1 out of 6 nodes (<60%): btn1 value/name changed -> diff mode preserves btn0 & btn1 ref_ids
    let mut root2 = root1.clone();
    root2.children[1].name = Evidence::Known("Item 1 Updated".into());
    let (_, _, second) = compute_and_commit_diff(
        0x700,
        "win: Editor",
        &root2,
        &mut reg,
        &diff_cfg,
        &obs_cfg,
        &[],
    );
    assert_eq!(second.mode_used, "diff");
    assert_eq!(second.modified, 1);
    assert_eq!(second.unchanged, 5);
    assert!(second.bytes_used <= diff_cfg.max_bytes);
    assert!(second.compact_text.contains("~ ["));
    assert!(second.compact_text.contains("= 5 controls unchanged"));
    assert_eq!(second.committed_nodes[1].ref_id, orig_btn0_ref);
    assert_eq!(second.committed_nodes[2].ref_id, orig_btn1_ref);
    assert!(reg.resolve(&orig_btn0_ref).is_ok());
    assert!(reg.resolve(&orig_btn1_ref).is_ok());

    // Mutate 5 out of 6 nodes (>60%) -> auto-reset to full_replaced & old refs tombstoned
    let mut root3 = root2.clone();
    for i in 0..5 {
        root3.children[i as usize].runtime_id = Evidence::Known(vec![1, 900 + i]);
        root3.children[i as usize].name = Evidence::Known(format!("Replaced {i}"));
        root3.children[i as usize].automation_id = Evidence::Known(format!("newBtn{i}"));
    }
    let (_, _, third) = compute_and_commit_diff(
        0x700,
        "win: Editor",
        &root3,
        &mut reg,
        &diff_cfg,
        &obs_cfg,
        &[],
    );
    assert_eq!(third.mode_used, "full_replaced");
    assert!(third.change_ratio > 0.60);
    assert_eq!(
        reg.resolve(&orig_btn0_ref).unwrap_err().code,
        ErrorCode::RefTombstoned
    );
}

#[test]
fn pack_compact_line_emits_value_and_toggle_state_within_budget() {
    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "Form",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    let mut edit = raw_ctrl(
        "edit",
        "Email",
        "txtEmail",
        vec![1, 2],
        true,
        Rect {
            left: 10,
            top: 10,
            right: 200,
            bottom: 40,
        },
    );
    edit.value = Evidence::Known("user@example.com".into());
    let mut chk = raw_ctrl(
        "checkbox",
        "Accept",
        "chkAccept",
        vec![1, 3],
        true,
        Rect {
            left: 10,
            top: 50,
            right: 150,
            bottom: 80,
        },
    );
    chk.toggle_state = Evidence::Known("on".into());
    root.children.push(edit);
    root.children.push(chk);

    let flat = fold_and_assign_refs(&root, &mut reg);
    let packed = pack_compact("win: Form", &flat, &BudgetConfig::default());
    assert!(packed.text.contains("val=\"user@example.com\""));
    assert!(packed.text.contains("toggle=on"));
}

#[test]
fn journal_batch_replay_and_act_vs_batch_collision() {
    use wp_core::journal::BatchJournalCheck;
    use wp_core::protocol::{BatchReceipt, BatchRequest, BatchStep, BatchStepResult};

    let journal = IdempotencyJournal::open_in_memory().unwrap();
    let act_req = ActRequest {
        ref_id: "e1".into(),
        action: ActionKind::Click,
        idempotency_key: Some("shared-key".into()),
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    };
    let act_hash = IdempotencyJournal::compute_request_hash(&act_req);

    let batch_req = BatchRequest {
        steps: vec![BatchStep::Act(act_req.clone())],
        stop_on_error: true,
        idempotency_key: Some("shared-key".into()),
        max_steps: Some(12),
        skip_delta: false,
    };
    let batch_hash = IdempotencyJournal::compute_batch_hash(&batch_req);
    let mut batch_skip = batch_req.clone();
    batch_skip.skip_delta = true;
    assert_ne!(
        batch_hash,
        IdempotencyJournal::compute_batch_hash(&batch_skip)
    );
    assert_ne!(act_hash, batch_hash);

    // Record batch under "shared-key"
    let breceipt = BatchReceipt {
        status: ActionStatus::Verified,
        total_steps: 1,
        completed_steps: 1,
        failed_step_index: None,
        step_results: vec![BatchStepResult::Act(ActionReceipt {
            status: ActionStatus::Verified,
            ref_id: "e1".into(),
            epoch: 1,
            channel: "uia_invoke".into(),
            detail: "ok".into(),
            error: None,
            witness: None,
            delta_compact: None,
        })],
        error: None,
        freeze_latency_ms: None,
        delta_compact: None,
    };
    journal
        .record_batch("shared-key", &batch_hash, &breceipt)
        .unwrap();

    // Replaying batch succeeds
    match journal.check_batch("shared-key", &batch_hash).unwrap() {
        BatchJournalCheck::Replay(r) => assert_eq!(r.status, ActionStatus::IdempotentReplay),
        BatchJournalCheck::Proceed => panic!("expected batch replay"),
    }

    // Checking act with same key collides with IdempotencyKeyConflict
    let err = journal.check("shared-key", &act_hash).unwrap_err();
    assert_eq!(err.code, ErrorCode::IdempotencyKeyConflict);
}

#[test]
fn phase2_worker_and_daemon_protocol_roundtrip() {
    use wp_core::protocol::{
        EffectWitness, SessionStatus, UiEventRecord, WaitCondition, WaitForRequest,
        WitnessConfidence,
    };

    let watch = WorkerRequest::WatchWindow { hwnd: 0x999 };
    let back_watch: WorkerRequest =
        serde_json::from_str(&serde_json::to_string(&watch).unwrap()).unwrap();
    assert!(matches!(
        back_watch,
        WorkerRequest::WatchWindow { hwnd: 0x999 }
    ));

    let ev_resp = WorkerResponse::Events {
        events: vec![UiEventRecord {
            seq: 1,
            hwnd: 0x999,
            kind: "property_changed".into(),
            detail: "Value".into(),
            timestamp_ms: 123,
        }],
        latest_seq: 1,
        dirty: true,
        last_location_change_ms: Some(120),
        aborted_by_takeover: false,
    };
    let back_ev: WorkerResponse =
        serde_json::from_str(&serde_json::to_string(&ev_resp).unwrap()).unwrap();
    assert!(matches!(
        back_ev,
        WorkerResponse::Events { latest_seq: 1, .. }
    ));

    let wait_req = DaemonRequest::WaitFor(WaitForRequest {
        target: Some(WindowTarget::Hwnd(0x999)),
        condition: WaitCondition::UiIdle { quiet_ms: 200 },
        timeout_ms: Some(1500),
    });
    let back_wait: DaemonRequest =
        serde_json::from_str(&serde_json::to_string(&wait_req).unwrap()).unwrap();
    assert!(matches!(back_wait, DaemonRequest::WaitFor(_)));

    let status = SessionStatus {
        daemon_pid: 4242,
        paused: false,
        active_epoch: 3,
        active_snapshot_id: Some("snap_3_999".into()),
        live_refs: 5,
        tombstoned_refs: 2,
        journal_entries: 1,
        takeover_active: false,
        takeover_reason: None,
        takeover_events_count: 0,
        takeover_episode_count: 0,
        takeover_events_in_episode: 0,
        takeover_mouse_telemetry: None,
        last_freeze_latency_ms: Some(12.5),
        watched_hwnds: 1,
        policy_profile: "standard".into(),
        worker_pid: Some(4343),
        worker_restarts: 1,
        worker_exhausted: false,
        flight_recorder_enabled: false,
        flight_events_count: 0,
        hud_enabled: false,
        journal_path: None,
        consent_mode: "deterministic".into(),
        active_session_rules: 0,
    };
    let back_st: SessionStatus =
        serde_json::from_str(&serde_json::to_string(&status).unwrap()).unwrap();
    assert_eq!(back_st.policy_profile, "standard");

    let witness = EffectWitness {
        verified: true,
        confidence: WitnessConfidence::High,
        signals: vec!["value_readback".into()],
        settle_elapsed_ms: 42,
    };
    let back_w: EffectWitness =
        serde_json::from_str(&serde_json::to_string(&witness).unwrap()).unwrap();
    assert_eq!(back_w, witness);
}

#[test]
fn semantic_diff_auto_resets_when_diff_budget_exceeded() {
    use wp_core::config::DiffBudgetConfig;
    use wp_core::diff::compute_and_commit_diff;

    let mut reg = RefRegistry::new();
    let tight_diff = DiffBudgetConfig {
        max_bytes: 120,
        max_nodes: 20,
    };
    let obs_cfg = BudgetConfig::default();

    let mut root1 = raw_ctrl(
        "window",
        "Editor",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    for i in 0..10 {
        root1.children.push(raw_ctrl(
            "button",
            &format!("ButtonLabelNumber_{i}"),
            &format!("btn_{i}"),
            vec![1, i + 10],
            true,
            Rect {
                left: 10,
                top: 20 + i * 35,
                right: 200,
                bottom: 50 + i * 35,
            },
        ));
    }
    let (_, _, first) = compute_and_commit_diff(
        0x800,
        "win: Editor",
        &root1,
        &mut reg,
        &tight_diff,
        &obs_cfg,
        &[],
    );
    assert_eq!(first.mode_used, "full_replaced");

    // Modify 3 out of 11 nodes (<60%), but formatted diff exceeds tight_diff.max_bytes (120B) -> full_replaced
    let mut root2 = root1.clone();
    for i in 0..3 {
        root2.children[i].name = Evidence::Known(format!("UpdatedButtonLongName_{i}_Extra"));
    }
    let (_, _, second) = compute_and_commit_diff(
        0x800,
        "win: Editor",
        &root2,
        &mut reg,
        &tight_diff,
        &obs_cfg,
        &[],
    );
    assert_eq!(second.mode_used, "full_replaced");
    assert!(second.change_ratio <= 0.60);
    assert!(second.bytes_used <= obs_cfg.max_bytes);
}

#[test]
fn journal_request_hash_covers_phase2_fields_and_reverse_collision() {
    use wp_core::journal::BatchJournalCheck;
    use wp_core::protocol::{BatchRequest, BatchStep, ExpectCondition};

    let base = ActRequest {
        ref_id: "e1".into(),
        action: ActionKind::Click,
        idempotency_key: Some("k".into()),
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    };
    let mut with_expect = base.clone();
    with_expect.expect = Some(ExpectCondition::FocusGained);
    let mut with_settle = base.clone();
    with_settle.settle_ms = Some(500);
    let mut with_consent = base.clone();
    with_consent.consent_token = Some("snap_1_100:e1:click".into());
    let mut with_force = base.clone();
    with_force.force_pointer = true;

    let h_base = IdempotencyJournal::compute_request_hash(&base);
    assert_ne!(
        h_base,
        IdempotencyJournal::compute_request_hash(&with_expect)
    );
    assert_ne!(
        h_base,
        IdempotencyJournal::compute_request_hash(&with_settle)
    );
    assert_ne!(
        h_base,
        IdempotencyJournal::compute_request_hash(&with_consent)
    );
    assert_ne!(
        h_base,
        IdempotencyJournal::compute_request_hash(&with_force)
    );

    // Record act first, then check_batch with same key -> IdempotencyKeyConflict
    let journal = IdempotencyJournal::open_in_memory().unwrap();
    let receipt = ActionReceipt {
        status: ActionStatus::Verified,
        ref_id: "e1".into(),
        epoch: 1,
        channel: "uia_invoke".into(),
        detail: "ok".into(),
        error: None,
        witness: None,
        delta_compact: None,
    };
    journal.record("k", &h_base, &receipt).unwrap();
    let batch = BatchRequest {
        steps: vec![BatchStep::Act(base)],
        stop_on_error: true,
        idempotency_key: Some("k".into()),
        max_steps: None,
        skip_delta: false,
    };
    let bhash = IdempotencyJournal::compute_batch_hash(&batch);
    let err = match journal.check_batch("k", &bhash) {
        Err(e) => e,
        Ok(BatchJournalCheck::Proceed | BatchJournalCheck::Replay(_)) => {
            panic!("expected conflict")
        }
    };
    assert_eq!(err.code, ErrorCode::IdempotencyKeyConflict);
}

// --- Phase 3 Contract Tests ---

#[test]
fn phase3_error_dispositions_and_protocol_frames_roundtrip() {
    use wp_core::protocol::{
        CdpOp, ChannelKind, ChannelOpRequest, ChannelRequest, ChannelResponse, ExcelOp,
        InspectVisualReceipt, InspectVisualRequest, SysOp, WorkerFrame, WorkerReplyFrame,
    };
    use wp_core::visual::{VisualMark, VisualStage};

    assert_eq!(
        ErrorCode::ExcelEditMode.default_disposition(),
        ErrorDisposition::InspectBeforeRetry
    );
    assert_eq!(
        ErrorCode::ExcelUnavailable.default_disposition(),
        ErrorDisposition::InspectBeforeRetry
    );
    assert_eq!(
        ErrorCode::CdpUnavailable.default_disposition(),
        ErrorDisposition::InspectBeforeRetry
    );
    assert_eq!(
        ErrorCode::VisualCircuitOpen.default_disposition(),
        ErrorDisposition::NeedUserApproval
    );
    assert_eq!(
        ErrorCode::CaptureStale.default_disposition(),
        ErrorDisposition::FallbackVisual
    );
    assert_eq!(
        ErrorCode::WorkerCrashed.default_disposition(),
        ErrorDisposition::SafeRetry
    );
    assert_eq!(
        ErrorCode::WorkerRestartExhausted.default_disposition(),
        ErrorDisposition::Fatal
    );

    let frame = WorkerFrame::Request {
        id: 7,
        req: WorkerRequest::Ping,
    };
    let fjson = serde_json::to_string(&frame).unwrap();
    let fback: WorkerFrame = serde_json::from_str(&fjson).unwrap();
    assert!(matches!(
        fback,
        WorkerFrame::Request {
            id: 7,
            req: WorkerRequest::Ping
        }
    ));

    let takeover_frame = WorkerFrame::SetTakeover { frozen: true };
    let tback: WorkerFrame =
        serde_json::from_str(&serde_json::to_string(&takeover_frame).unwrap()).unwrap();
    assert!(matches!(tback, WorkerFrame::SetTakeover { frozen: true }));

    let reply = WorkerReplyFrame {
        id: 7,
        resp: WorkerResponse::Pong { pid: 9911 },
    };
    let rback: WorkerReplyFrame =
        serde_json::from_str(&serde_json::to_string(&reply).unwrap()).unwrap();
    assert_eq!(rback.id, 7);
    assert!(matches!(rback.resp, WorkerResponse::Pong { pid: 9911 }));

    let ch_sys = ChannelRequest::Sys(SysOp::ReadFileTail {
        path: "app.log".into(),
        max_bytes: Some(2048),
    });
    let ch_excel = ChannelRequest::Excel(ExcelOp::ReadRange {
        workbook: None,
        sheet: Some("Sheet1".into()),
        range: "A1:C10".into(),
    });
    let ch_cdp = ChannelRequest::Cdp(CdpOp::ListTargets { port: Some(9222) });
    for c in [ch_sys, ch_excel, ch_cdp] {
        let dreq = DaemonRequest::ChannelOp(ChannelOpRequest::new(c));
        let back: DaemonRequest =
            serde_json::from_str(&serde_json::to_string(&dreq).unwrap()).unwrap();
        assert!(matches!(back, DaemonRequest::ChannelOp(_)));
    }

    let cresp = ChannelResponse {
        channel: ChannelKind::ExcelCom,
        ok: true,
        summary: "read 3x10".into(),
        data: serde_json::json!({"rows": 10}),
        elapsed_ms: 4.5,
    };
    let cback: ChannelResponse =
        serde_json::from_str(&serde_json::to_string(&cresp).unwrap()).unwrap();
    assert_eq!(cback.channel, ChannelKind::ExcelCom);

    let vreq = DaemonRequest::InspectVisual(InspectVisualRequest {
        target: WindowTarget::Hwnd(0x222),
        stage: VisualStage::V1Ocr,
        roi: None,
        caller_supports_vision: false,
        max_bytes: Some(2048),
    });
    let vback: DaemonRequest =
        serde_json::from_str(&serde_json::to_string(&vreq).unwrap()).unwrap();
    assert!(matches!(vback, DaemonRequest::InspectVisual(_)));

    let vrec = InspectVisualReceipt {
        capture_id: "cap_1_222".into(),
        hwnd: 0x222,
        stage: VisualStage::V1Ocr,
        dpi: 144,
        roi: Rect {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        },
        marks: vec![VisualMark {
            id: "v1".into(),
            text: "Confirm".into(),
            rect: Rect {
                left: 10,
                top: 20,
                right: 90,
                bottom: 50,
            },
            dhash: 0x1234,
            source: Some("ocr".into()),
            confidence: Some(0.98),
        }],
        compact_text: "v1 \"Confirm\"".into(),
        image_b64: None,
        image_mime: None,
        bytes_used: 12,
        elapsed_ms: 15.0,
    };
    let vrec_back: InspectVisualReceipt =
        serde_json::from_str(&serde_json::to_string(&vrec).unwrap()).unwrap();
    assert_eq!(vrec_back.capture_id, "cap_1_222");
}

#[test]
fn visual_capture_store_enforces_one_use_ttl_hwnd_and_dhash() {
    use wp_core::visual::{compute_dhash_from_luma, VisualCaptureStore, VisualMark, VisualStage};

    let mut luma_a = vec![0u8; 36 * 32];
    for y in 0..32 {
        for x in 0..36 {
            luma_a[y * 36 + x] = (x * 7) as u8;
        }
    }
    let hash_a = compute_dhash_from_luma(&luma_a, 36, 32);

    // Inverted gradient -> completely different dHash (>4 bits)
    let luma_b: Vec<u8> = luma_a.iter().map(|v| 255 - *v).collect();
    let hash_b = compute_dhash_from_luma(&luma_b, 36, 32);
    assert_ne!(hash_a, hash_b);

    let mut store = VisualCaptureStore::with_limits(4, 5000, 4);
    let cap = store.mint_capture(
        0x100,
        VisualStage::V1Ocr,
        Rect {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        },
        hash_a,
        96,
        1000,
        vec![VisualMark {
            id: "v1".into(),
            text: "Key sk-test1234567890abcdefghijklmnop".into(),
            rect: Rect {
                left: 10,
                top: 10,
                right: 100,
                bottom: 40,
            },
            dhash: hash_a,
            source: Some("ocr".into()),
            confidence: None,
        }],
    );
    // Redacted on mint
    assert!(!cap.marks[0].text.contains("sk-test"));
    assert!(cap.marks[0].text.contains("[REDACTED:SECRET]"));

    // Valid resolve within TTL & matching dHash
    assert!(store
        .resolve_mark(&cap.capture_id, "v1", Some(0x100), 1200, Some(hash_a))
        .is_ok());

    // Wrong HWND -> CaptureStale
    assert_eq!(
        store
            .resolve_mark(&cap.capture_id, "v1", Some(0x999), 1200, Some(hash_a))
            .unwrap_err()
            .code,
        ErrorCode::CaptureStale
    );

    // Expired TTL -> CaptureStale
    assert_eq!(
        store
            .resolve_mark(&cap.capture_id, "v1", Some(0x100), 7000, Some(hash_a))
            .unwrap_err()
            .code,
        ErrorCode::CaptureStale
    );

    // Mutated dHash -> CaptureStale
    assert_eq!(
        store
            .resolve_mark(&cap.capture_id, "v1", Some(0x100), 1200, Some(hash_b))
            .unwrap_err()
            .code,
        ErrorCode::CaptureStale
    );

    // One-use consume blocks replay
    store.consume_capture(&cap.capture_id).unwrap();
    assert_eq!(
        store
            .resolve_mark(&cap.capture_id, "v1", Some(0x100), 1200, Some(hash_a))
            .unwrap_err()
            .code,
        ErrorCode::CaptureStale
    );
}

#[test]
fn visual_circuit_breaker_trips_at_3_image_calls_and_resets_on_effect() {
    use wp_core::visual::{
        nms_dedup, resize_dims_max_edge, CandidateBox, VisualCircuitBreaker, VisualStage,
    };

    let mut cb = VisualCircuitBreaker::new(3);
    // V1Ocr (0 image tokens) never trips the image circuit breaker
    for _ in 0..5 {
        cb.check_allowed(0x10, VisualStage::V1Ocr).unwrap();
        cb.record_call(0x10, VisualStage::V1Ocr);
    }
    assert_eq!(cb.consecutive_count(0x10), 0);

    // V2Som / V4Raw allow 3 calls, then trip on 4th
    for _ in 0..3 {
        cb.check_allowed(0x10, VisualStage::V2Som).unwrap();
        cb.record_call(0x10, VisualStage::V2Som);
    }
    let err = cb.check_allowed(0x10, VisualStage::V4Raw).unwrap_err();
    assert_eq!(err.code, ErrorCode::VisualCircuitOpen);
    assert_eq!(err.disposition, ErrorDisposition::NeedUserApproval);
    assert_eq!(cb.total_trips(), 1);

    // Verified EffectWitness resets counter
    cb.record_verified_effect(0x10);
    assert_eq!(cb.consecutive_count(0x10), 0);
    cb.check_allowed(0x10, VisualStage::V2Som).unwrap();

    // NMS dedup merges overlapping boxes and caps at max_marks
    let cands = vec![
        CandidateBox {
            rect: Rect {
                left: 10,
                top: 10,
                right: 110,
                bottom: 50,
            },
            text: "A".into(),
            source: "ocr".into(),
            score: 0.9,
        },
        CandidateBox {
            rect: Rect {
                left: 12,
                top: 12,
                right: 112,
                bottom: 52,
            },
            text: "".into(),
            source: "cv".into(),
            score: 0.5,
        },
        CandidateBox {
            rect: Rect {
                left: 200,
                top: 10,
                right: 300,
                bottom: 50,
            },
            text: "B".into(),
            source: "uia".into(),
            score: 0.8,
        },
    ];
    let kept = nms_dedup(cands, 0.60, 25);
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].text, "A");
    assert_eq!(kept[1].text, "B");

    let (w, h, scale) = resize_dims_max_edge(2048, 1024, 1024);
    assert_eq!((w, h), (1024, 512));
    assert!((scale - 0.5).abs() < 1e-6);
}

// --- Phase 3 (M1) Contract Tests ---

#[test]
fn visual_act_hash_ignores_key_and_consent_and_conflicts_on_diff_payload() {
    use wp_core::protocol::{ExpectCondition, VisualActRequest};

    let base = VisualActRequest {
        capture_id: "cap_1_100".into(),
        mark_id: Some("v1".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: Some("vis-key-1".into()),
        settle_ms: Some(250),
        expect: Some(ExpectCondition::AnyUiChange),
        consent_token: None,
    };

    let mut diff_key_and_consent = base.clone();
    diff_key_and_consent.idempotency_key = Some("vis-key-2".into());
    diff_key_and_consent.consent_token = Some("cap_1_100:v1:click".into());

    let h_base = IdempotencyJournal::compute_visual_act_hash(&base);
    assert_eq!(
        h_base,
        IdempotencyJournal::compute_visual_act_hash(&diff_key_and_consent)
    );

    let mut diff_mark = base.clone();
    diff_mark.mark_id = Some("v2".into());
    let h_diff_mark = IdempotencyJournal::compute_visual_act_hash(&diff_mark);
    assert_ne!(h_base, h_diff_mark);

    let mut diff_action = base.clone();
    diff_action.action = ActionKind::SetValue {
        text: "hello".into(),
    };
    assert_ne!(
        h_base,
        IdempotencyJournal::compute_visual_act_hash(&diff_action)
    );

    let mut diff_settle = base.clone();
    diff_settle.settle_ms = Some(500);
    assert_ne!(
        h_base,
        IdempotencyJournal::compute_visual_act_hash(&diff_settle)
    );

    let mut diff_expect = base.clone();
    diff_expect.expect = None;
    assert_ne!(
        h_base,
        IdempotencyJournal::compute_visual_act_hash(&diff_expect)
    );

    // Journal replay & conflict check
    let journal = IdempotencyJournal::open_in_memory().unwrap();
    let receipt = ActionReceipt {
        status: ActionStatus::Verified,
        ref_id: "cap_1_100:v1".into(),
        epoch: 1,
        channel: "visual_pointer".into(),
        detail: "clicked".into(),
        error: None,
        witness: None,
        delta_compact: None,
    };
    assert!(matches!(
        journal.check("vis-key-1", &h_base).unwrap(),
        JournalCheck::Proceed
    ));
    journal.record("vis-key-1", &h_base, &receipt).unwrap();

    match journal.check("vis-key-1", &h_base).unwrap() {
        JournalCheck::Replay(r) => assert_eq!(r.status, ActionStatus::IdempotentReplay),
        JournalCheck::Proceed => panic!("expected visual_act replay"),
    }

    let err = journal.check("vis-key-1", &h_diff_mark).unwrap_err();
    assert_eq!(err.code, ErrorCode::IdempotencyKeyConflict);
    assert_eq!(err.disposition, ErrorDisposition::InspectBeforeRetry);
}

#[test]
fn visual_dpi_scaling_intersection_and_shift_helpers() {
    use wp_core::visual::{
        rects_intersect, scale_rect_to_buffer, unscale_rect_from_buffer, win_rect_shifted,
        VisualCaptureStore, VisualMark, VisualStage,
    };

    // 150% DPI round-trip: physical screen (100,200)-(700,650) vs 400x300 buffer (scale = 2/3)
    // and physical (100,200)-(500,500) vs 600x450 buffer (scale = 1.5)
    let origin = Rect {
        left: 100,
        top: 200,
        right: 700,
        bottom: 650,
    };
    let phys = Rect {
        left: 130,
        top: 230,
        right: 280,
        bottom: 290,
    };
    let scaled_down = scale_rect_to_buffer(phys, origin, 2.0 / 3.0, 2.0 / 3.0, 400, 300);
    assert_eq!(
        scaled_down,
        Rect {
            left: 20,
            top: 20,
            right: 120,
            bottom: 60,
        }
    );
    let roundtrip_down = unscale_rect_from_buffer(scaled_down, origin, 2.0 / 3.0, 2.0 / 3.0);
    assert_eq!(roundtrip_down, phys);

    let scaled_up = scale_rect_to_buffer(phys, origin, 1.5, 1.5, 900, 675);
    assert_eq!(
        scaled_up,
        Rect {
            left: 45,
            top: 45,
            right: 270,
            bottom: 135,
        }
    );
    let roundtrip_up = unscale_rect_from_buffer(scaled_up, origin, 1.5, 1.5);
    assert_eq!(roundtrip_up, phys);

    // Out-of-bounds clamping
    let outside = Rect {
        left: 50,
        top: 150,
        right: 900,
        bottom: 800,
    };
    assert_eq!(
        scale_rect_to_buffer(outside, origin, 1.5, 1.5, 600, 450),
        Rect {
            left: 0,
            top: 0,
            right: 600,
            bottom: 450,
        }
    );

    // rects_intersect
    let a = Rect {
        left: 10,
        top: 10,
        right: 50,
        bottom: 50,
    };
    let b = Rect {
        left: 40,
        top: 40,
        right: 80,
        bottom: 80,
    };
    let touching = Rect {
        left: 50,
        top: 10,
        right: 90,
        bottom: 50,
    };
    let disjoint = Rect {
        left: 100,
        top: 100,
        right: 140,
        bottom: 140,
    };
    assert!(rects_intersect(a, b));
    assert!(!rects_intersect(a, touching));
    assert!(!rects_intersect(a, disjoint));

    // win_rect_shifted
    let w0 = Rect {
        left: 100,
        top: 100,
        right: 500,
        bottom: 400,
    };
    let w_within = Rect {
        left: 102,
        top: 99,
        right: 501,
        bottom: 398,
    };
    let w_shifted_left = Rect {
        left: 103,
        top: 100,
        right: 500,
        bottom: 400,
    };
    let w_resized = Rect {
        left: 100,
        top: 100,
        right: 503,
        bottom: 400,
    };
    assert!(!win_rect_shifted(w0, w_within, 2));
    assert!(win_rect_shifted(w0, w_shifted_left, 2));
    assert!(win_rect_shifted(w0, w_resized, 2));

    // VisualCaptureStore::contains_capture tracks eviction and consumption
    let mut store = VisualCaptureStore::with_limits(2, 5000, 4);
    let c1 = store.mint_capture(
        0x1,
        VisualStage::V1Ocr,
        w0,
        1,
        96,
        100,
        vec![VisualMark {
            id: "v1".into(),
            text: "OK".into(),
            rect: a,
            dhash: 1,
            source: None,
            confidence: None,
        }],
    );
    let c2 = store.mint_capture(0x2, VisualStage::V1Ocr, w0, 2, 96, 100, vec![]);
    assert!(store.contains_capture(&c1.capture_id));
    assert!(store.contains_capture(&c2.capture_id));

    let c3 = store.mint_capture(0x3, VisualStage::V1Ocr, w0, 3, 96, 100, vec![]);
    assert!(!store.contains_capture(&c1.capture_id));
    assert!(store.contains_capture(&c2.capture_id));
    assert!(store.contains_capture(&c3.capture_id));

    store.consume_capture(&c2.capture_id).unwrap();
    assert!(!store.contains_capture(&c2.capture_id));
}

#[test]
fn visual_protocol_win_rect_fields_are_backward_compatible() {
    use wp_core::protocol::{VisualActionRequest, VisualCaptureData};
    use wp_core::visual::VisualStage;

    // Legacy JSON without win_rect / expected_win_rect deserializes cleanly with None
    let legacy_cap_json = r#"{
        "hwnd": 256,
        "stage": "v1_ocr",
        "dpi": 96,
        "roi_phys": {"left":0,"top":0,"right":400,"bottom":300},
        "roi_dhash": 42,
        "marks": [],
        "elapsed_ms": 5.0
    }"#;
    let legacy_cap: VisualCaptureData = serde_json::from_str(legacy_cap_json).unwrap();
    assert_eq!(legacy_cap.win_rect, None);
    let reserialized_cap = serde_json::to_string(&legacy_cap).unwrap();
    assert!(!reserialized_cap.contains("win_rect"));

    let legacy_act_json = r#"{
        "hwnd": 256,
        "rect": {"left":10,"top":10,"right":50,"bottom":30},
        "expected_dhash": 42,
        "max_dhash_distance": 4,
        "action": {"type":"click"}
    }"#;
    let legacy_act: VisualActionRequest = serde_json::from_str(legacy_act_json).unwrap();
    assert_eq!(legacy_act.expected_win_rect, None);
    let reserialized_act = serde_json::to_string(&legacy_act).unwrap();
    assert!(!reserialized_act.contains("expected_win_rect"));

    // Populated win_rect / expected_win_rect round-trip
    let win = Rect {
        left: 10,
        top: 20,
        right: 810,
        bottom: 620,
    };
    let cap = VisualCaptureData {
        hwnd: 0x100,
        stage: VisualStage::V2Som,
        dpi: 144,
        roi_phys: win,
        win_rect: Some(win),
        roi_dhash: 99,
        marks: vec![],
        password_rects_phys: vec![],
        roi_tile_dhashes: vec![],
        image_b64: None,
        image_mime: None,
        elapsed_ms: 12.0,
    };
    let cap_back: VisualCaptureData =
        serde_json::from_str(&serde_json::to_string(&cap).unwrap()).unwrap();
    assert_eq!(cap_back.win_rect, Some(win));

    let act = VisualActionRequest {
        hwnd: 0x100,
        rect: Rect {
            left: 20,
            top: 30,
            right: 80,
            bottom: 60,
        },
        dhash_rect: None,
        expected_win_rect: Some(win),
        expected_dhash: 99,
        max_dhash_distance: 4,
        action: ActionKind::Click,
        settle_ms: None,
        expect: None,
    };
    let act_back: VisualActionRequest =
        serde_json::from_str(&serde_json::to_string(&act).unwrap()).unwrap();
    assert_eq!(act_back.expected_win_rect, Some(win));
}

#[test]
fn budget_default_toml_loads_visual_and_worker_sections() {
    use wp_core::config::{RuntimeConfig, VisualConfig, WorkerConfig};
    use wp_core::flight::FlightConfig;

    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg_dir = manifest_dir.join("../../config");
    let cfg = RuntimeConfig::load_from_dir(&cfg_dir).unwrap();
    assert_eq!(cfg.visual, VisualConfig::default());
    assert_eq!(cfg.worker, WorkerConfig::default());
    assert_eq!(cfg.flight_recorder, FlightConfig::default());
}

#[test]
fn worker_frame_roundtrip_avoids_op_tag_collision_for_channel_and_visual_requests() {
    use wp_core::protocol::{
        CdpOp, ChannelRequest, ExcelOp, SysOp, VisualActionRequest, VisualCaptureRequest,
        WorkerFrame,
    };
    use wp_core::visual::VisualStage;

    let frames = vec![
        WorkerFrame::Request {
            id: 1,
            req: WorkerRequest::Channel {
                req: ChannelRequest::Sys(SysOp::ListProcesses),
                sys_guard: None,
                sys_write_guard: None,
                cdp_guard: None,
                excel_guard: None,
                office_guard: None,
            },
        },
        WorkerFrame::Request {
            id: 2,
            req: WorkerRequest::Channel {
                req: ChannelRequest::Excel(ExcelOp::ReadRange {
                    workbook: None,
                    sheet: Some("Sheet1".into()),
                    range: "A1:B2".into(),
                }),
                sys_guard: None,
                sys_write_guard: None,
                cdp_guard: None,
                excel_guard: None,
                office_guard: None,
            },
        },
        WorkerFrame::Request {
            id: 3,
            req: WorkerRequest::Channel {
                req: ChannelRequest::Cdp(CdpOp::ClickSelector {
                    port: Some(9222),
                    target_id: "tab-1".into(),
                    frame_id: None,
                    selector: "#submit".into(),
                    input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
                }),
                sys_guard: None,
                sys_write_guard: None,
                cdp_guard: None,
                excel_guard: None,
                office_guard: None,
            },
        },
        WorkerFrame::Request {
            id: 4,
            req: WorkerRequest::CaptureVisual(VisualCaptureRequest {
                hwnd: 0x1234,
                stage: VisualStage::V2Som,
                roi: None,
                password_rects: vec![],
                som_max_edge: 1024,
                raw_max_edge: 1280,
                som_max_marks: 25,
                caller_supports_vision: true,
                onnx_sidecar_enabled: false,
                onnx_sidecar_pipe: String::new(),
                onnx_timeout_ms: 1500,
            }),
        },
        WorkerFrame::Request {
            id: 5,
            req: WorkerRequest::ExecuteVisualAction(VisualActionRequest {
                hwnd: 0x1234,
                rect: Rect {
                    left: 10,
                    top: 20,
                    right: 110,
                    bottom: 60,
                },
                dhash_rect: None,
                expected_win_rect: Some(Rect {
                    left: 0,
                    top: 0,
                    right: 800,
                    bottom: 600,
                }),
                expected_dhash: 0xdeadbeef,
                max_dhash_distance: 4,
                action: ActionKind::Click,
                settle_ms: Some(250),
                expect: None,
            }),
        },
    ];

    for frame in frames {
        let json = serde_json::to_string(&frame).unwrap();
        let back: WorkerFrame = serde_json::from_str(&json).unwrap();
        match (&frame, &back) {
            (
                WorkerFrame::Request {
                    id: id_a,
                    req: WorkerRequest::Channel { req: ch_a, .. },
                },
                WorkerFrame::Request {
                    id: id_b,
                    req: WorkerRequest::Channel { req: ch_b, .. },
                },
            ) => {
                assert_eq!(id_a, id_b);
                assert_eq!(ch_a, ch_b);
            }
            (
                WorkerFrame::Request {
                    id: id_a,
                    req: WorkerRequest::CaptureVisual(va),
                },
                WorkerFrame::Request {
                    id: id_b,
                    req: WorkerRequest::CaptureVisual(vb),
                },
            ) => {
                assert_eq!(id_a, id_b);
                assert_eq!(va, vb);
            }
            (
                WorkerFrame::Request {
                    id: id_a,
                    req: WorkerRequest::ExecuteVisualAction(aa),
                },
                WorkerFrame::Request {
                    id: id_b,
                    req: WorkerRequest::ExecuteVisualAction(ab),
                },
            ) => {
                assert_eq!(id_a, id_b);
                assert_eq!(aa, ab);
            }
            _ => panic!("mismatched WorkerFrame roundtrip: {json}"),
        }
    }
}

// --- v1.1.0 (M1) Channel Policy, Path Boundary & Consent Tests ---

#[test]
fn channel_op_request_wire_backward_compatibility_and_consent_token() {
    use wp_core::protocol::{CdpOp, ChannelOpRequest, ChannelRequest, SysOp};

    // Legacy wire JSON without consent_token deserializes with None and re-serializes identically.
    let legacy_json =
        r#"{"method":"channel_op","params":{"channel":"sys","op":{"op":"list_processes"}}}"#;
    let parsed: DaemonRequest = serde_json::from_str(legacy_json).unwrap();
    match &parsed {
        DaemonRequest::ChannelOp(ch) => {
            assert_eq!(ch.request, ChannelRequest::Sys(SysOp::ListProcesses));
            assert_eq!(ch.consent_token, None);
        }
        other => panic!("expected ChannelOp, got {other:?}"),
    }
    assert_eq!(serde_json::to_string(&parsed).unwrap(), legacy_json);

    // With consent_token populated, token sits at params level alongside channel & op.
    let consented = DaemonRequest::ChannelOp(
        ChannelOpRequest::from(ChannelRequest::Cdp(CdpOp::ClickSelector {
            port: Some(9222),
            target_id: "t1".into(),
            frame_id: None,
            selector: "#go".into(),
            input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
        }))
        .with_consent_token(Some(
            "channel:cdp:click_selector:9222:t1:frame=top:#go".into(),
        )),
    );
    let json = serde_json::to_string(&consented).unwrap();
    assert_eq!(
        json,
        r##"{"method":"channel_op","params":{"channel":"cdp","op":{"op":"click_selector","port":9222,"target_id":"t1","selector":"#go","input_mode":"trusted_input"},"consent_token":"channel:cdp:click_selector:9222:t1:frame=top:#go"}}"##
    );
    let back: DaemonRequest = serde_json::from_str(&json).unwrap();
    match back {
        DaemonRequest::ChannelOp(ch) => {
            assert_eq!(
                ch.consent_token.as_deref(),
                Some("channel:cdp:click_selector:9222:t1:frame=top:#go")
            );
        }
        other => panic!("expected ChannelOp, got {other:?}"),
    }
}

#[test]
fn config_loads_channel_policy_defaults_and_overrides() {
    use wp_core::config::{default_denied_path_patterns, RuntimeConfig};

    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = RuntimeConfig::load_from_dir(&manifest_dir.join("../../config")).unwrap();
    assert!(cfg.channels.require_consent_on_mutating);
    assert!(cfg.channels.sys.allowed_read_roots.is_empty());
    assert!(!cfg.channels.sys.allow_clipboard_read);
    assert_eq!(
        cfg.channels.sys.denied_path_patterns,
        default_denied_path_patterns()
    );

    let mut custom = RuntimeConfig::default();
    custom
        .parse_policy_toml(
            r#"
[channels]
require_consent_on_mutating = false

[channels.sys]
allowed_read_roots = ["C:\\Workspace", "D:\\Logs"]
allow_clipboard_read = true
denied_path_patterns = ["custom.secret"]
"#,
        )
        .unwrap();
    assert!(!custom.channels.require_consent_on_mutating);
    assert_eq!(
        custom.channels.sys.allowed_read_roots,
        vec![r"C:\Workspace", r"D:\Logs"]
    );
    assert!(custom.channels.sys.allow_clipboard_read);
    assert_eq!(
        custom.channels.sys.denied_path_patterns,
        vec!["custom.secret"]
    );
}

#[test]
fn policy_channel_sys_clipboard_and_read_only_ops() {
    use wp_core::config::RuntimeConfig;
    use wp_core::policy::{PolicyDecision, PolicyEngine, PolicyProfile};
    use wp_core::protocol::{CdpOp, ChannelRequest, ExcelOp, SysOp};

    let ro_ops = [
        ChannelRequest::Sys(SysOp::ListProcesses),
        ChannelRequest::Excel(ExcelOp::GetWorkbookStatus),
        ChannelRequest::Excel(ExcelOp::ReadRange {
            workbook: None,
            sheet: None,
            range: "A1:B2".into(),
        }),
        ChannelRequest::Cdp(CdpOp::ListTargets { port: Some(9222) }),
        ChannelRequest::Cdp(CdpOp::ObserveDom {
            port: None,
            target_id: "t1".into(),
            frame_id: None,
            max_bytes: Some(1024),
        }),
    ];

    for profile in [
        PolicyProfile::Readonly,
        PolicyProfile::Standard,
        PolicyProfile::VmSandbox,
    ] {
        let mut cfg = RuntimeConfig::default();
        cfg.profile = profile;
        let pe = PolicyEngine::from_config(&cfg);
        for op in &ro_ops {
            assert_eq!(PolicyEngine::expected_channel_consent_scope(op), None);
            assert!(pe.evaluate_channel_op(op, None).is_allowed());
        }
    }

    let clip_req = ChannelRequest::Sys(SysOp::GetClipboardText);
    assert_eq!(
        PolicyEngine::expected_channel_consent_scope(&clip_req),
        None
    );

    // Denied by default in Standard and Readonly
    for profile in [PolicyProfile::Standard, PolicyProfile::Readonly] {
        let mut cfg = RuntimeConfig::default();
        cfg.profile = profile;
        let pe = PolicyEngine::from_config(&cfg);
        assert!(matches!(
            pe.evaluate_channel_op(&clip_req, None),
            PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied
        ));

        cfg.channels.sys.allow_clipboard_read = true;
        let pe_opt_in = PolicyEngine::from_config(&cfg);
        assert!(pe_opt_in.evaluate_channel_op(&clip_req, None).is_allowed());
    }

    // Allowed in VmSandbox
    let mut vm_cfg = RuntimeConfig::default();
    vm_cfg.profile = PolicyProfile::VmSandbox;
    assert!(PolicyEngine::from_config(&vm_cfg)
        .evaluate_channel_op(&clip_req, None)
        .is_allowed());
}

#[test]
fn policy_channel_sys_path_boundaries_and_bypass_guards() {
    use wp_core::config::RuntimeConfig;
    use wp_core::policy::{PolicyDecision, PolicyEngine, PolicyProfile};
    use wp_core::protocol::{ChannelRequest, SysOp};

    let base = std::env::temp_dir().join(format!("wp_m1_path_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let allowed = base.join("allowed");
    let allowed_evil = base.join("allowed_evil");
    let outside = base.join("outside");
    std::fs::create_dir_all(allowed.join("sub")).unwrap();
    std::fs::create_dir_all(allowed.join(".ssh")).unwrap();
    std::fs::create_dir_all(allowed.join("AppData/Local/Google/Chrome/User Data/Default")).unwrap();
    std::fs::create_dir_all(allowed.join("Windows/System32/config")).unwrap();
    std::fs::create_dir_all(&allowed_evil).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let ok_file = allowed.join("sub/report.log");
    std::fs::write(&ok_file, "ok").unwrap();
    std::fs::write(allowed.join(".ssh/id_rsa"), "key").unwrap();
    std::fs::write(allowed.join(".env"), "SECRET=1").unwrap();
    std::fs::write(allowed.join(".env.local"), "SECRET=2").unwrap();
    std::fs::write(allowed.join("NTUSER.DAT"), "hive").unwrap();
    std::fs::write(allowed.join("Windows/System32/config/SAM"), "sam").unwrap();
    std::fs::write(
        allowed.join("AppData/Local/Google/Chrome/User Data/Default/Cookies"),
        "cookie",
    )
    .unwrap();
    std::fs::write(allowed_evil.join("ok.txt"), "evil").unwrap();
    std::fs::write(outside.join("secret.txt"), "out").unwrap();

    let stat = |p: String| ChannelRequest::Sys(SysOp::FileStat { path: p });
    let tail = |p: String| {
        ChannelRequest::Sys(SysOp::ReadFileTail {
            path: p,
            max_bytes: Some(256),
        })
    };

    // 1. Default empty allowed_read_roots denies Standard/Readonly, allows VmSandbox
    let default_pe = PolicyEngine::from_config(&RuntimeConfig::default());
    assert!(matches!(
        default_pe.evaluate_channel_op(&stat(ok_file.to_string_lossy().into()), None),
        PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied
    ));
    let mut vm_cfg = RuntimeConfig::default();
    vm_cfg.profile = PolicyProfile::VmSandbox;
    assert!(PolicyEngine::from_config(&vm_cfg)
        .evaluate_channel_op(
            &stat(outside.join("secret.txt").to_string_lossy().into()),
            None
        )
        .is_allowed());

    // 2. Configure allowed_read_roots + custom pattern (must still enforce built-ins!)
    let mut cfg = RuntimeConfig::default();
    cfg.channels.sys.allowed_read_roots = vec![allowed.to_string_lossy().into_owned()];
    cfg.channels.sys.denied_path_patterns = vec!["custom_blocked.txt".into()];
    let pe = PolicyEngine::from_config(&cfg);

    // Allowed regular file & missing FileStat inside allowed root (case-insensitive on Windows)
    assert!(pe
        .evaluate_channel_op(&tail(ok_file.to_string_lossy().into()), None)
        .is_allowed());
    assert!(pe
        .evaluate_channel_op(&stat(ok_file.to_string_lossy().to_uppercase()), None)
        .is_allowed());
    assert!(pe
        .evaluate_channel_op(
            &stat(allowed.join("new_dir/missing.txt").to_string_lossy().into()),
            None
        )
        .is_allowed());

    // Empty / whitespace -> InvalidRequest
    assert!(matches!(
        pe.evaluate_channel_op(&stat("   ".into()), None),
        PolicyDecision::Deny(ref e) if e.code == ErrorCode::InvalidRequest
    ));

    // Verbatim/device prefixes, drive-relative, raw '..', NTFS ADS, sibling prefix, outside -> PolicyDenied
    let denied_paths = vec![
        format!(r"\\?\{}", ok_file.display()),
        r"\\.\pipe\winpercept".to_string(),
        format!("//?/{}", ok_file.to_string_lossy().replace('\\', "/")),
        "//./pipe/winpercept".to_string(),
        "C:relative.txt".to_string(),
        "C:".to_string(),
        format!("{}\\..\\outside\\secret.txt", allowed.display()),
        format!("{}\\missing\\..\\outside\\secret.txt", allowed.display()),
        format!("{}:$DATA", ok_file.display()),
        format!("{}\\.env::$DATA", allowed.display()),
        allowed_evil.join("ok.txt").to_string_lossy().into_owned(),
        outside.join("secret.txt").to_string_lossy().into_owned(),
        allowed.join(".ssh/id_rsa").to_string_lossy().into_owned(),
        format!("{}\\.ssh \\id_rsa", allowed.display()),
        allowed.join(".env").to_string_lossy().into_owned(),
        allowed.join(".env.local").to_string_lossy().into_owned(),
        format!("{}\\.env.", allowed.display()),
        allowed.join("NTUSER.DAT").to_string_lossy().into_owned(),
        format!("{}\\ntuser.dat ", allowed.display()),
        allowed
            .join("Windows/System32/config/SAM")
            .to_string_lossy()
            .into_owned(),
        allowed
            .join("AppData/Local/Google/Chrome/User Data/Default/Cookies")
            .to_string_lossy()
            .into_owned(),
        allowed
            .join("sub/custom_blocked.txt")
            .to_string_lossy()
            .into_owned(),
    ];
    for p in denied_paths {
        assert!(
            matches!(
                pe.evaluate_channel_op(&stat(p.clone()), None),
                PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied
            ),
            "expected PolicyDenied for {p}"
        );
    }

    // 3. NTFS directory junction inside allowed pointing to outside -> PolicyDenied (existing & missing child)
    #[cfg(windows)]
    {
        let junc = allowed.join("escape_junction");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junc)
            .arg(&outside)
            .output();
        if let Ok(out) = status {
            if out.status.success() {
                assert!(matches!(
                    pe.evaluate_channel_op(&stat(junc.join("secret.txt").to_string_lossy().into()), None),
                    PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied
                ));
                assert!(matches!(
                    pe.evaluate_channel_op(&stat(junc.join("nonexistent_in_outside.txt").to_string_lossy().into()), None),
                    PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied
                ));
            }
        }
        // Broken symlink fail-closed if symlink creation is permitted on host
        let broken = allowed.join("broken_link.txt");
        if std::os::windows::fs::symlink_file(outside.join("does_not_exist.txt"), &broken).is_ok() {
            assert!(matches!(
                pe.evaluate_channel_op(&stat(broken.to_string_lossy().into()), None),
                PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied
            ));
        }
    }

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn policy_channel_mutating_ops_consent_all_five_and_profiles() {
    use wp_core::config::RuntimeConfig;
    use wp_core::policy::{PolicyDecision, PolicyEngine, PolicyProfile};
    use wp_core::protocol::{CdpOp, ChannelRequest, ExcelOp, SysOp};

    let ops = vec![
        (
            ChannelRequest::Sys(SysOp::SetClipboardText {
                text: "secret_clip_payload_xyz".into(),
            }),
            "secret_clip_payload_xyz",
        ),
        (
            ChannelRequest::Excel(ExcelOp::WriteCell {
                workbook: Some(r"C:\work\book.xlsx".into()),
                sheet: None,
                cell: "B2".into(),
                value: "secret_cell_payload_xyz".into(),
            }),
            "secret_cell_payload_xyz",
        ),
        (
            ChannelRequest::Excel(ExcelOp::WriteRange {
                workbook: Some(r"C:\work\book.xlsx".into()),
                sheet: Some("Sales".into()),
                range: "A1:B2".into(),
                values: vec![vec!["secret_range_payload_xyz".into()]],
            }),
            "secret_range_payload_xyz",
        ),
        (
            ChannelRequest::Cdp(CdpOp::ClickSelector {
                port: None,
                target_id: "t1".into(),
                frame_id: None,
                selector: "#submit".into(),
                input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
            }),
            "",
        ),
        (
            ChannelRequest::Cdp(CdpOp::SetValueSelector {
                port: Some(9333),
                target_id: "t2".into(),
                frame_id: None,
                selector: "#pwd".into(),
                value: "secret_cdp_payload_xyz".into(),
                input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
            }),
            "secret_cdp_payload_xyz",
        ),
    ];

    let cell_scope = PolicyEngine::expected_channel_consent_scope(&ops[1].0).unwrap();
    assert!(cell_scope.starts_with("channel:excel:write_cell:wb="));
    assert!(cell_scope.contains(":active:B2:"));

    let range_scope = PolicyEngine::expected_channel_consent_scope(&ops[2].0).unwrap();
    assert!(range_scope.starts_with("channel:excel:write_range:wb="));
    assert!(range_scope.contains(":Sales:A1:B2:"));

    assert_eq!(
        PolicyEngine::expected_channel_consent_scope(&ops[3].0).as_deref(),
        Some("channel:cdp:click_selector:9222:t1:frame=top:#submit")
    );

    let cdp_set_scope = PolicyEngine::expected_channel_consent_scope(&ops[4].0).unwrap();
    assert!(cdp_set_scope.starts_with("channel:cdp:set_value_selector:9333:t2:frame=top:#pwd:"));
    assert_eq!(
        cdp_set_scope.len(),
        "channel:cdp:set_value_selector:9333:t2:frame=top:#pwd:".len() + 64
    );

    // Changing only the payload must produce a different consent_token for all value-carrying ops
    let mut changed_cell = ops[1].0.clone();
    if let ChannelRequest::Excel(ExcelOp::WriteCell { value, .. }) = &mut changed_cell {
        *value = "different_cell_value".into();
    }
    assert_ne!(
        PolicyEngine::expected_channel_consent_scope(&changed_cell),
        Some(cell_scope.clone())
    );
    let mut changed_range = ops[2].0.clone();
    if let ChannelRequest::Excel(ExcelOp::WriteRange { values, .. }) = &mut changed_range {
        values[0][0] = "tampered".into();
    }
    assert_ne!(
        PolicyEngine::expected_channel_consent_scope(&changed_range),
        Some(range_scope.clone())
    );
    let mut changed_cdp = ops[4].0.clone();
    if let ChannelRequest::Cdp(CdpOp::SetValueSelector { value, .. }) = &mut changed_cdp {
        *value = "different_cdp_value".into();
    }
    assert_ne!(
        PolicyEngine::expected_channel_consent_scope(&changed_cdp),
        Some(cdp_set_scope.clone())
    );

    let clip_scope = PolicyEngine::expected_channel_consent_scope(&ops[0].0).unwrap();
    assert!(clip_scope.starts_with("channel:sys:set_clipboard_text:"));
    assert_eq!(
        clip_scope.len(),
        "channel:sys:set_clipboard_text:".len() + 64
    );

    let std_pe = PolicyEngine::from_config(&RuntimeConfig::default());
    let mut ro_cfg = RuntimeConfig::default();
    ro_cfg.profile = PolicyProfile::Readonly;
    let ro_pe = PolicyEngine::from_config(&ro_cfg);
    let mut vm_cfg = RuntimeConfig::default();
    vm_cfg.profile = PolicyProfile::VmSandbox;
    let vm_pe = PolicyEngine::from_config(&vm_cfg);
    let mut noconsent_cfg = RuntimeConfig::default();
    noconsent_cfg.channels.require_consent_on_mutating = false;
    let noconsent_pe = PolicyEngine::from_config(&noconsent_cfg);

    for (req, secret_val) in &ops {
        let scope = PolicyEngine::expected_channel_consent_scope(req).unwrap();

        // Readonly denies all mutating channel ops
        assert!(matches!(
            ro_pe.evaluate_channel_op(req, Some(&scope)),
            PolicyDecision::Deny(ref e) if e.code == ErrorCode::PolicyDenied
        ));

        // VmSandbox allows without token
        assert!(vm_pe.evaluate_channel_op(req, None).is_allowed());

        // Standard with require_consent_on_mutating = false allows without token
        assert!(noconsent_pe.evaluate_channel_op(req, None).is_allowed());

        // Standard without token or mismatched token -> RequireConsent without leaking payload
        for bad_tok in [None, Some("wrong_token")] {
            match std_pe.evaluate_channel_op(req, bad_tok) {
                PolicyDecision::RequireConsent {
                    reason,
                    expected_scope,
                } => {
                    assert_eq!(expected_scope, scope);
                    if !secret_val.is_empty() {
                        assert!(!reason.contains(secret_val));
                    }
                    let err = PolicyDecision::RequireConsent {
                        reason,
                        expected_scope,
                    }
                    .into_result()
                    .unwrap_err();
                    assert_eq!(err.code, ErrorCode::ConsentRequired);
                    assert_eq!(
                        err.details.as_deref(),
                        Some(format!("expected_consent_token={scope}").as_str())
                    );
                }
                other => panic!("expected RequireConsent, got {other:?}"),
            }
        }

        // Standard with exact token -> Allow
        assert!(std_pe.evaluate_channel_op(req, Some(&scope)).is_allowed());
    }

    // WP-045: Excel writes omitting workbook OR passing basename/relative/device paths fail closed under Standard.
    for bad_wb in [
        None,
        Some("   ".to_string()),
        Some("same.xlsx".to_string()),
        Some("Book1".to_string()),
        Some(r".\same.xlsx".to_string()),
        Some(r"dirA\same.xlsx".to_string()),
        Some(r"..\same.xlsx".to_string()),
        Some("C:same.xlsx".to_string()),
        Some(r"\dir\same.xlsx".to_string()),
        Some(r"\\.\pipe\wp".to_string()),
        Some(r"C:\Temp\book.xlsx:ads".to_string()),
        Some(r"\\server\share".to_string()),
    ] {
        let bad_cell = ChannelRequest::Excel(ExcelOp::WriteCell {
            workbook: bad_wb.clone(),
            sheet: Some("Sheet1".into()),
            cell: "C1".into(),
            value: "v".into(),
        });
        assert!(
            matches!(
                std_pe.evaluate_channel_op(&bad_cell, None),
                PolicyDecision::Deny(ref e) if e.code == ErrorCode::InvalidRequest
            ),
            "expected InvalidRequest for bad_wb={bad_wb:?}"
        );
        assert!(vm_pe.evaluate_channel_op(&bad_cell, None).is_allowed());

        let bad_range = ChannelRequest::Excel(ExcelOp::WriteRange {
            workbook: bad_wb.clone(),
            sheet: Some("Sheet1".into()),
            range: "A1:B1".into(),
            values: vec![vec!["a".into(), "b".into()]],
        });
        assert!(
            matches!(
                std_pe.evaluate_channel_op(&bad_range, None),
                PolicyDecision::Deny(ref e) if e.code == ErrorCode::InvalidRequest
            ),
            "expected InvalidRequest for bad_wb={bad_wb:?}"
        );
    }

    // WP-047: CDP alias targets fail closed under Standard; origin + nav loaderId + full URL + DOM fingerprint bind consent scope.
    assert_eq!(
        PolicyEngine::normalize_cdp_origin("HTTP://127.0.0.1:56658/a?marker=1#top"),
        "http://127.0.0.1:56658"
    );
    assert_eq!(
        PolicyEngine::normalize_cdp_origin("file:///C:/Temp/test.html"),
        "file://"
    );
    assert_eq!(
        PolicyEngine::normalize_cdp_url("HTTP://127.0.0.1:56658"),
        "http://127.0.0.1:56658/"
    );
    assert_eq!(
        PolicyEngine::normalize_cdp_url("HTTP://127.0.0.1:56658?x=1#Tab"),
        "http://127.0.0.1:56658/?x=1#Tab"
    );
    let alias_click = ChannelRequest::Cdp(CdpOp::ClickSelector {
        port: Some(9351),
        target_id: "first".into(),
        frame_id: None,
        selector: "#wp-button".into(),
        input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
    });
    assert!(matches!(
        std_pe.evaluate_channel_op(&alias_click, None),
        PolicyDecision::Deny(ref e) if e.code == ErrorCode::InvalidRequest
    ));
    let bound_click = ChannelRequest::Cdp(CdpOp::ClickSelector {
        port: Some(9351),
        target_id: "TID1".into(),
        frame_id: None,
        selector: "#wp-button".into(),
        input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
    });
    let fp_save = r#"{"tag":"button","text":"Save Draft"}"#;
    let fp_delete = r#"{"tag":"button","text":"Delete Account"}"#;
    // Missing or sentinel "none" loaderId must fail closed (never produce nav=none).
    for bad_loader in ["", "   ", "none", "NONE"] {
        assert!(PolicyEngine::expected_cdp_bound_consent_scope(
            &bound_click,
            "http://127.0.0.1:56658/a",
            bad_loader,
            "http://127.0.0.1:56658/a",
            fp_save,
        )
        .is_none());
        assert!(matches!(
            std_pe.evaluate_cdp_mutation_with_context(
                &bound_click,
                None,
                "http://127.0.0.1:56658/a",
                bad_loader,
                "http://127.0.0.1:56658/a",
                fp_save,
            ),
            PolicyDecision::Deny(ref e) if e.code == ErrorCode::ConsentRequired
        ));
    }
    let tok_a = PolicyEngine::expected_cdp_bound_consent_scope(
        &bound_click,
        "http://127.0.0.1:56658/a",
        "loader-1",
        "http://127.0.0.1:56658/a",
        fp_save,
    )
    .unwrap();
    let tok_b = PolicyEngine::expected_cdp_bound_consent_scope(
        &bound_click,
        "http://127.0.0.1:56659/b",
        "loader-1",
        "http://127.0.0.1:56659/b",
        fp_save,
    )
    .unwrap();
    let tok_nav2 = PolicyEngine::expected_cdp_bound_consent_scope(
        &bound_click,
        "http://127.0.0.1:56658/a",
        "loader-2",
        "http://127.0.0.1:56658/a",
        fp_save,
    )
    .unwrap();
    let tok_push = PolicyEngine::expected_cdp_bound_consent_scope(
        &bound_click,
        "http://127.0.0.1:56658/a",
        "loader-1",
        "http://127.0.0.1:56658/admin/delete",
        fp_save,
    )
    .unwrap();
    let tok_hash = PolicyEngine::expected_cdp_bound_consent_scope(
        &bound_click,
        "http://127.0.0.1:56658/a",
        "loader-1",
        "http://127.0.0.1:56658/a#danger",
        fp_save,
    )
    .unwrap();
    let tok_dom = PolicyEngine::expected_cdp_bound_consent_scope(
        &bound_click,
        "http://127.0.0.1:56658/a",
        "loader-1",
        "http://127.0.0.1:56658/a",
        fp_delete,
    )
    .unwrap();
    assert_ne!(tok_a, tok_b);
    assert_ne!(tok_a, tok_nav2);
    assert_ne!(tok_a, tok_push);
    assert_ne!(tok_a, tok_hash);
    assert_ne!(tok_a, tok_dom);
    assert!(std_pe
        .evaluate_cdp_mutation_with_context(
            &bound_click,
            Some(&tok_a),
            "http://127.0.0.1:56658/a",
            "loader-1",
            "http://127.0.0.1:56658/a",
            fp_save,
        )
        .is_allowed());
    assert!(matches!(
        std_pe.evaluate_cdp_mutation_with_context(
            &bound_click,
            Some(&tok_a),
            "http://127.0.0.1:56659/b",
            "loader-1",
            "http://127.0.0.1:56659/b",
            fp_save,
        ),
        PolicyDecision::RequireConsent { ref expected_scope, .. } if expected_scope == &tok_b
    ));
    assert!(matches!(
        std_pe.evaluate_cdp_mutation_with_context(
            &bound_click,
            Some(&tok_a),
            "http://127.0.0.1:56658/a",
            "loader-2",
            "http://127.0.0.1:56658/a",
            fp_save,
        ),
        PolicyDecision::RequireConsent { ref expected_scope, .. } if expected_scope == &tok_nav2
    ));
    assert!(matches!(
        std_pe.evaluate_cdp_mutation_with_context(
            &bound_click,
            Some(&tok_a),
            "http://127.0.0.1:56658/a",
            "loader-1",
            "http://127.0.0.1:56658/admin/delete",
            fp_save,
        ),
        PolicyDecision::RequireConsent { ref expected_scope, .. } if expected_scope == &tok_push
    ));
    assert!(matches!(
        std_pe.evaluate_cdp_mutation_with_context(
            &bound_click,
            Some(&tok_a),
            "http://127.0.0.1:56658/a",
            "loader-1",
            "http://127.0.0.1:56658/a#danger",
            fp_save,
        ),
        PolicyDecision::RequireConsent { ref expected_scope, .. } if expected_scope == &tok_hash
    ));
    assert!(matches!(
        std_pe.evaluate_cdp_mutation_with_context(
            &bound_click,
            Some(&tok_a),
            "http://127.0.0.1:56658/a",
            "loader-1",
            "http://127.0.0.1:56658/a",
            fp_delete,
        ),
        PolicyDecision::RequireConsent { ref expected_scope, .. } if expected_scope == &tok_dom
    ));
}

#[test]
fn window_foreground_compat_and_role_summary_helpers() {
    use wp_core::pack::summarize_snapshot_roles;
    use wp_core::protocol::WindowSummary;

    let legacy_json = r#"{"hwnd":10,"pid":2,"process_name":"a.exe","title":"T","class_name":"C","dpi":96,"awareness":"PM_AWARE","rect":{"left":0,"top":0,"right":10,"bottom":10}}"#;
    let ws: WindowSummary = serde_json::from_str(legacy_json).unwrap();
    assert!(!ws.is_foreground);

    let fg: WindowTarget = serde_json::from_str(r#""foreground""#).unwrap();
    assert_eq!(fg, WindowTarget::Foreground);
    assert_eq!(serde_json::to_string(&fg).unwrap(), r#""foreground""#);

    let mut reg = RefRegistry::new();
    let mut root = raw_ctrl(
        "window",
        "App",
        "",
        vec![1, 1],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
    );
    root.children.push(raw_ctrl(
        "document",
        "Input",
        "",
        vec![1, 2],
        true,
        Rect {
            left: 0,
            top: 0,
            right: 100,
            bottom: 30,
        },
    ));
    root.children.push(raw_ctrl(
        "button",
        "Send",
        "",
        vec![1, 3],
        true,
        Rect {
            left: 100,
            top: 0,
            right: 160,
            bottom: 30,
        },
    ));
    root.children.push(raw_ctrl(
        "button",
        "Attach",
        "",
        vec![1, 4],
        true,
        Rect {
            left: 160,
            top: 0,
            right: 220,
            bottom: 30,
        },
    ));
    let nodes = fold_and_assign_refs(&root, &mut reg);
    assert_eq!(
        summarize_snapshot_roles(&nodes, 3),
        "button:2, document:1, window:1"
    );
    let matched = filter_nodes(
        &nodes,
        &QueryFilter {
            role: Some("  Document ".into()),
            ..Default::default()
        },
    );
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].role, "document");
}

#[test]
fn journal_diagnostics_error_context_and_quarantine() {
    use wp_core::journal::{diagnose_journal, quarantine_journal, IdempotencyJournal};

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("wp_jtest_{}_{nonce}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();

    // 1. Directory passed as journal path fails with stage/path context.
    let dir_as_db = base.join("dir_db");
    std::fs::create_dir_all(&dir_as_db).unwrap();
    let err = IdempotencyJournal::open(&dir_as_db)
        .err()
        .expect("dir must fail");
    assert!(err.message.contains("stage=create_dir"));
    assert!(err.message.contains("dir_db"));
    assert!(err.details.as_deref().unwrap_or("").contains("sidecars=["));
    let ddiag = diagnose_journal(&dir_as_db, true);
    assert!(!ddiag.ok);
    assert!(ddiag
        .checks
        .iter()
        .any(|c| c.name == "journal_files" && c.status == "fail"));

    // 2. Corrupt header detected by diagnose_journal and open error includes sqlite code.
    let corrupt_db = base.join("corrupt.db");
    std::fs::write(&corrupt_db, b"NOT_A_VALID_SQLITE_HEADER_123456").unwrap();
    let cdiag = diagnose_journal(&corrupt_db, false);
    assert!(!cdiag.ok);
    assert!(cdiag
        .checks
        .iter()
        .any(|c| c.name == "sqlite_header" && c.status == "fail"));
    let cerr = IdempotencyJournal::open(&corrupt_db)
        .err()
        .expect("corrupt db must fail");
    assert!(cerr.message.contains("sqlite_code="));
    assert!(cerr.message.contains("corrupt.db"));

    // 3. Quarantine moves db + wal + shm atomically without deleting bytes, enabling clean reopen.
    let q_db = base.join("quarantine.db");
    let q_wal = base.join("quarantine.db-wal");
    let q_shm = base.join("quarantine.db-shm");
    std::fs::write(&q_db, b"DB_BYTES_1234567").unwrap();
    std::fs::write(&q_wal, b"WAL_BYTES").unwrap();
    std::fs::write(&q_shm, b"SHM_BYTES").unwrap();
    let qrep = quarantine_journal(&q_db).unwrap();
    assert!(qrep.ok);
    assert_eq!(qrep.moved_files.len(), 3);
    assert!(!q_db.exists() && !q_wal.exists() && !q_shm.exists());
    let bdir = std::path::PathBuf::from(qrep.backup_dir.unwrap());
    assert_eq!(
        std::fs::read(bdir.join("quarantine.db")).unwrap(),
        b"DB_BYTES_1234567"
    );
    assert_eq!(
        std::fs::read(bdir.join("quarantine.db-wal")).unwrap(),
        b"WAL_BYTES"
    );
    assert_eq!(
        std::fs::read(bdir.join("quarantine.db-shm")).unwrap(),
        b"SHM_BYTES"
    );

    let fresh = IdempotencyJournal::open(&q_db).unwrap();
    assert_eq!(fresh.count(), 0);
    drop(fresh);
    let hdiag = diagnose_journal(&q_db, true);
    assert!(hdiag.ok);
    assert!(hdiag
        .checks
        .iter()
        .any(|c| c.name == "wal_mode_probe" && c.status == "ok"));
    assert!(hdiag
        .checks
        .iter()
        .any(|c| c.name == "sqlite_quick_check" && c.status == "ok"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn journal_same_path_noop_and_locked_quarantine() {
    use std::os::windows::fs::OpenOptionsExt;
    use wp_core::journal::{describe_journal_files, quarantine_journal, same_path};

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("wp_jlock_{}_{nonce}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();

    // 1. same_path handles .., case difference, and verbatim \\?\ prefix.
    let p_direct = base.join("journal.db");
    let p_dotdot = base.join("sub").join("..").join("JOURNAL.DB");
    let p_verbatim = std::path::PathBuf::from(format!(r"\\?\{}", p_direct.display()));
    assert!(same_path(&p_direct, &p_dotdot));
    assert!(same_path(&p_direct, &p_verbatim));

    // 2. Absent files report size_bytes == None (OBS-006) and noop quarantine.
    let metas = describe_journal_files(&p_direct);
    assert!(metas.iter().all(|m| !m.exists && m.size_bytes.is_none()));
    let noop = quarantine_journal(&p_direct).unwrap();
    assert!(noop.ok && noop.noop && noop.backup_dir.is_none() && noop.moved_files.is_empty());

    // 3. Exclusively locked journal returns JOURNAL_IN_USE and removes empty backup dir.
    std::fs::write(&p_direct, b"SQLite format 3\0").unwrap();
    let _exclusive = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&p_direct)
        .expect("open exclusive lock");
    let err = quarantine_journal(&p_direct)
        .err()
        .expect("locked file must refuse quarantine");
    assert!(
        err.message.contains("JOURNAL_IN_USE"),
        "got: {}",
        err.message
    );
    assert!(
        err.message.contains("os_error=Some(32)"),
        "got: {}",
        err.message
    );
    assert!(
        err.details
            .as_deref()
            .unwrap_or("")
            .contains("empty_backup_dir_removed=true"),
        "got details: {:?}",
        err.details
    );
    let backups: Vec<_> = std::fs::read_dir(&base)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("journal-backup-")
        })
        .collect();
    assert!(
        backups.is_empty(),
        "empty backup dir should be cleaned up: {backups:?}"
    );
    drop(_exclusive);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn excel_consent_scope_binds_workbook_when_provided() {
    use wp_core::policy::PolicyEngine;
    use wp_core::protocol::{ChannelRequest, ExcelOp};

    let legacy = ChannelRequest::Excel(ExcelOp::WriteCell {
        workbook: None,
        sheet: Some("WPTest".into()),
        cell: "C1".into(),
        value: "hello".into(),
    });
    let wb_a = ChannelRequest::Excel(ExcelOp::WriteCell {
        workbook: Some(r"C:\Temp\BookA.xlsx".into()),
        sheet: Some("WPTest".into()),
        cell: "C1".into(),
        value: "hello".into(),
    });
    let wb_a_case = ChannelRequest::Excel(ExcelOp::WriteCell {
        workbook: Some("c:/temp/sub/../booka.xlsx".into()),
        sheet: Some("WPTest".into()),
        cell: "C1".into(),
        value: "hello".into(),
    });
    let wb_b = ChannelRequest::Excel(ExcelOp::WriteCell {
        workbook: Some(r"C:\Temp\BookB.xlsx".into()),
        sheet: Some("WPTest".into()),
        cell: "C1".into(),
        value: "hello".into(),
    });
    let wb_same_dir_a = ChannelRequest::Excel(ExcelOp::WriteCell {
        workbook: Some(r"C:\dirA\same.xlsx".into()),
        sheet: Some("WPTest".into()),
        cell: "C1".into(),
        value: "hello".into(),
    });
    let wb_same_dir_b = ChannelRequest::Excel(ExcelOp::WriteCell {
        workbook: Some(r"C:\dirB\same.xlsx".into()),
        sheet: Some("WPTest".into()),
        cell: "C1".into(),
        value: "hello".into(),
    });

    let s_legacy = PolicyEngine::expected_channel_consent_scope(&legacy).unwrap();
    let s_a = PolicyEngine::expected_channel_consent_scope(&wb_a).unwrap();
    let s_a_case = PolicyEngine::expected_channel_consent_scope(&wb_a_case).unwrap();
    let s_b = PolicyEngine::expected_channel_consent_scope(&wb_b).unwrap();
    let s_same_a = PolicyEngine::expected_channel_consent_scope(&wb_same_dir_a).unwrap();
    let s_same_b = PolicyEngine::expected_channel_consent_scope(&wb_same_dir_b).unwrap();

    assert!(s_legacy.starts_with("channel:excel:write_cell:WPTest:C1:"));
    assert!(s_a.starts_with("channel:excel:write_cell:wb="));
    assert_eq!(
        s_a, s_a_case,
        "Windows case, slash, and '..' canonicalization must match"
    );
    assert_ne!(s_a, s_legacy);
    assert_ne!(s_a, s_b);
    assert_ne!(
        s_same_a, s_same_b,
        "same basename in distinct directories must yield distinct consent scopes"
    );
    assert!(PolicyEngine::is_explicit_full_workbook_path(
        r"\\server\share\book.xlsx"
    ));
    assert!(PolicyEngine::is_explicit_full_workbook_path(
        r"\\?\C:\Temp\book.xlsx"
    ));
    assert!(!PolicyEngine::is_explicit_full_workbook_path("same.xlsx"));
    assert!(!PolicyEngine::is_explicit_full_workbook_path(
        r".\same.xlsx"
    ));
}

#[test]
fn wp031_takeover_episode_counts_and_wp037_listitem_click_policy() {
    use wp_core::evidence::Evidence;
    use wp_core::identity::{BoundRef, ElementFingerprint};
    use wp_core::policy::{PolicyDecision, PolicyEngine};
    use wp_core::protocol::{ActionKind, Rect};
    use wp_core::takeover::{TakeoverCore, TakeoverReason};

    // WP-031: repeated triggers within one freeze count as 1 episode; resume clears in-episode count.
    let mut core = TakeoverCore::new(250, 40);
    assert!(core.trigger(TakeoverReason::PhysicalKeyboard));
    assert!(!core.trigger(TakeoverReason::PhysicalKeyboard));
    assert!(!core.trigger(TakeoverReason::PhysicalKeyboard));
    assert_eq!(core.events_count, 3);
    assert_eq!(core.episode_count, 1);
    assert_eq!(core.events_in_episode, 3);
    core.resume();
    assert_eq!(core.events_count, 3);
    assert_eq!(core.episode_count, 1);
    assert_eq!(core.events_in_episode, 0);
    assert!(core.trigger(TakeoverReason::PhysicalMouse));
    assert_eq!(core.events_count, 4);
    assert_eq!(core.episode_count, 2);
    assert_eq!(core.events_in_episode, 1);

    // WP-037: selecting a listitem named "delete-me" is allowed, while double_click or button "Delete" requires consent.
    let policy = PolicyEngine::from_config(&wp_core::config::RuntimeConfig::default());
    let make_bound = |role: &str, name: &str| BoundRef {
        ref_id: "e1".into(),
        snapshot_id: "snap_1".into(),
        epoch: 1,
        hwnd: 1,
        is_password: false,
        is_destructive: true,
        fingerprint: ElementFingerprint {
            runtime_id: Evidence::Known(vec![1, 2]),
            automation_id: Evidence::Absent,
            role: role.into(),
            name: Evidence::Known(name.into()),
            path: "0".into(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 100,
                bottom: 24,
            },
        },
    };
    let li = make_bound("listitem", "delete-me");
    assert!(matches!(
        policy.evaluate_act(
            "explorer.exe",
            "Folder",
            "snap_1",
            &li,
            &ActionKind::Click,
            None
        ),
        PolicyDecision::Allow
    ));
    assert!(matches!(
        policy.evaluate_act(
            "explorer.exe",
            "Folder",
            "snap_1",
            &li,
            &ActionKind::DoubleClick,
            None
        ),
        PolicyDecision::RequireConsent { .. }
    ));
    let btn = make_bound("button", "Delete");
    assert!(matches!(
        policy.evaluate_act(
            "explorer.exe",
            "Folder",
            "snap_1",
            &btn,
            &ActionKind::Click,
            None
        ),
        PolicyDecision::RequireConsent { .. }
    ));
}

#[test]
fn wp032_to_wp035_protocol_policy_and_window_action_hash() {
    use wp_core::config::RuntimeConfig;
    use wp_core::evidence::Evidence;
    use wp_core::identity::{BoundRef, ElementFingerprint};
    use wp_core::journal::IdempotencyJournal;
    use wp_core::policy::{PolicyDecision, PolicyEngine, PolicyProfile};
    use wp_core::protocol::{
        ActionKind, MouseButton, Point, Rect, WindowActionKind, WindowActionRequest,
    };

    // ActionKind serde round-trips for TypeText, Hotkey, Drag
    let actions = vec![
        ActionKind::TypeText {
            text: "hello\nworld".into(),
            clear_first: true,
        },
        ActionKind::Hotkey {
            hotkey: "Shift+Delete".into(),
        },
        ActionKind::Drag {
            points: vec![Point { x: 10, y: 20 }, Point { x: 80, y: 90 }],
            button: MouseButton::Left,
            step_ms: Some(10),
            hold_ms: Some(25),
            focus_first: true,
        },
    ];
    for act in actions {
        let json = serde_json::to_string(&act).unwrap();
        let back: ActionKind = serde_json::from_str(&json).unwrap();
        assert_eq!(act, back);
    }

    let std_policy = PolicyEngine::from_config(&RuntimeConfig::default());
    let mut ro_cfg = RuntimeConfig::default();
    ro_cfg.profile = PolicyProfile::Readonly;
    let ro_policy = PolicyEngine::from_config(&ro_cfg);
    let mut sb_cfg = RuntimeConfig::default();
    sb_cfg.profile = PolicyProfile::VmSandbox;
    let sb_policy = PolicyEngine::from_config(&sb_cfg);

    let li = BoundRef {
        ref_id: "e9".into(),
        snapshot_id: "snap_2".into(),
        epoch: 2,
        hwnd: 0x200,
        is_password: false,
        is_destructive: false,
        fingerprint: ElementFingerprint {
            runtime_id: Evidence::Known(vec![9]),
            automation_id: Evidence::Absent,
            role: "listitem".into(),
            name: Evidence::Known("notes.txt".into()),
            path: "0".into(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 100,
                bottom: 24,
            },
        },
    };

    // Destructive chord requires normalized scope even on non-destructive listitem
    match std_policy.evaluate_act(
        "explorer.exe",
        "Docs",
        "snap_2",
        &li,
        &ActionKind::Hotkey {
            hotkey: " Shift + Del ".into(),
        },
        None,
    ) {
        PolicyDecision::RequireConsent { expected_scope, .. } => {
            assert_eq!(expected_scope, "snap_2:e9:hotkey:shift+delete");
        }
        other => panic!("expected RequireConsent, got {other:?}"),
    }
    assert_eq!(
        std_policy.evaluate_act(
            "explorer.exe",
            "Docs",
            "snap_2",
            &li,
            &ActionKind::Hotkey {
                hotkey: "shift+delete".into(),
            },
            Some("snap_2:e9:hotkey:shift+delete"),
        ),
        PolicyDecision::Allow
    );

    // Kill-switch blocked even in VmSandbox; OS lock chords blocked in Standard
    assert!(matches!(
        sb_policy.evaluate_act(
            "notepad.exe",
            "Notepad",
            "snap_2",
            &li,
            &ActionKind::Hotkey {
                hotkey: "ctrl+alt+pause".into(),
            },
            None,
        ),
        PolicyDecision::Deny(_)
    ));
    assert!(matches!(
        std_policy.evaluate_act(
            "notepad.exe",
            "Notepad",
            "snap_2",
            &li,
            &ActionKind::Hotkey {
                hotkey: "win+l".into(),
            },
            None,
        ),
        PolicyDecision::Deny(_)
    ));

    // Drag with <2 points is rejected by policy
    assert!(matches!(
        std_policy.evaluate_act(
            "mspaint.exe",
            "Paint",
            "snap_2",
            &li,
            &ActionKind::Drag {
                points: vec![Point { x: 1, y: 1 }],
                button: MouseButton::Left,
                step_ms: None,
                hold_ms: None,
                focus_first: false,
            },
            None,
        ),
        PolicyDecision::Deny(_)
    ));

    // WindowAction gating + hash uniqueness
    match std_policy.evaluate_window_action(
        "notepad.exe",
        "Notepad",
        0x200,
        WindowActionKind::CloseTab,
        None,
    ) {
        PolicyDecision::RequireConsent { expected_scope, .. } => {
            assert_eq!(expected_scope, "window:0x200:close_tab");
        }
        other => panic!("expected RequireConsent, got {other:?}"),
    }
    assert!(matches!(
        ro_policy.evaluate_window_action(
            "notepad.exe",
            "Notepad",
            0x200,
            WindowActionKind::Close,
            Some("window:0x200:close"),
        ),
        PolicyDecision::Deny(_)
    ));
    let w_close = WindowActionRequest {
        target: None,
        ref_id: None,
        action: WindowActionKind::Close,
        idempotency_key: None,
        consent_token: None,
        settle_ms: None,
        wait_closed_ms: None,
    };
    let w_tab = WindowActionRequest {
        action: WindowActionKind::CloseTab,
        ..w_close.clone()
    };
    assert_ne!(
        IdempotencyJournal::compute_window_action_hash(&w_close, 0x200),
        IdempotencyJournal::compute_window_action_hash(&w_tab, 0x200)
    );
    assert_ne!(
        IdempotencyJournal::compute_window_action_hash(&w_close, 0x200),
        IdempotencyJournal::compute_window_action_hash(&w_close, 0x201)
    );
}

#[test]
fn visual_relative_point_guards_stage_bounds_password_and_tile_dhash() {
    use wp_core::protocol::VisualActionRequest;
    use wp_core::visual::{
        compute_roi_tile_dhashes_bgra, tile_rect_for_index, VisualCaptureStore, VisualStage,
    };

    let roi = Rect {
        left: 100,
        top: 50,
        right: 260,
        bottom: 210,
    };
    let pw = Rect {
        left: 120,
        top: 70,
        right: 160,
        bottom: 95,
    };
    let mut store = VisualCaptureStore::new();

    // 1. V1Ocr rejects relative clicks.
    let v1 = store.mint_capture_with_meta(
        0x100,
        VisualStage::V1Ocr,
        roi,
        0xAAA,
        96,
        1_000,
        vec![],
        vec![pw],
        vec![],
    );
    assert_eq!(
        store
            .resolve_relative_point_with_tile(&v1.capture_id, 0.5, 0.5, None, None, 1_100)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // 2. BGRA 16x16 tile dHashes select matching tile rect and exact dHash.
    let (w, h) = (160u32, 160u32);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let lum = ((x * 3 + y * 5) % 256) as u8;
            bgra[idx] = lum;
            bgra[idx + 1] = lum;
            bgra[idx + 2] = lum;
            bgra[idx + 3] = 255;
        }
    }
    let tiles = compute_roi_tile_dhashes_bgra(&bgra, w, h);
    assert_eq!(tiles.len(), 256);

    let v2 = store.mint_capture_with_meta(
        0x100,
        VisualStage::V2Som,
        roi,
        0xBBB,
        96,
        1_000,
        vec![],
        vec![pw],
        tiles.clone(),
    );
    // Out-of-bounds and NaN coordinates rejected.
    assert_eq!(
        store
            .resolve_relative_point_with_tile(&v2.capture_id, 1.2, 0.5, None, None, 1_100)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        store
            .resolve_relative_point_with_tile(&v2.capture_id, f32::NAN, 0.5, None, None, 1_100)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    // Target overlapping redacted password box is blocked.
    assert_eq!(
        store
            .resolve_relative_point_with_tile(&v2.capture_id, 0.25, 0.2, Some(32), None, 1_100)
            .unwrap_err()
            .code,
        ErrorCode::PrivacyAppBlocked
    );
    // Safe point returns exact 16x16 tile rect and tile dHash.
    let (_cap, patch, dhash_rect, dhash) = store
        .resolve_relative_point_with_tile(&v2.capture_id, 0.8, 0.75, Some(24), Some(0x100), 1_100)
        .unwrap();
    let expected_tx = ((0.8f32 * 15.0).round() as usize).min(15);
    let expected_ty = ((0.75f32 * 15.0).round() as usize).min(15);
    assert_eq!(
        dhash_rect,
        tile_rect_for_index(roi, expected_tx, expected_ty)
    );
    assert_eq!(dhash, tiles[expected_ty * 16 + expected_tx]);
    assert!(patch.width() > 0 && patch.height() > 0);

    // 3. Empty tile grid falls back safely to whole ROI rect + roi_dhash.
    let v4 = store.mint_capture_with_meta(
        0x100,
        VisualStage::V4Raw,
        roi,
        0xCCC,
        96,
        1_000,
        vec![],
        vec![],
        vec![],
    );
    let (_cap4, _p4, dhash_rect4, dhash4) = store
        .resolve_relative_point_with_tile(&v4.capture_id, 0.5, 0.5, None, None, 1_100)
        .unwrap();
    assert_eq!(dhash_rect4, roi);
    assert_eq!(dhash4, 0xCCC);

    // 4. VisualActionRequest.dhash_rect is backward-compatible when omitted or populated.
    let act_with_tile = VisualActionRequest {
        hwnd: 0x100,
        rect: patch,
        dhash_rect: Some(dhash_rect),
        expected_win_rect: Some(roi),
        expected_dhash: dhash,
        max_dhash_distance: 4,
        action: ActionKind::Click,
        settle_ms: None,
        expect: None,
    };
    let encoded = serde_json::to_string(&act_with_tile).unwrap();
    let decoded: VisualActionRequest = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.dhash_rect, Some(dhash_rect));
}
