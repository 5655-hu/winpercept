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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
    );
    root.children.push(raw_ctrl(
        "button",
        "Delete",
        "btnDel",
        vec![42, 99],
        true,
        Rect { left: 10, top: 10, right: 110, bottom: 50 },
    ));
    let nodes = fold_and_assign_refs(&root, &mut reg);
    let btn_ref = nodes[1].ref_id.clone();
    reg.commit_snapshot(0x100, nodes);
    let bound = reg.resolve(&btn_ref).unwrap().clone();

    let fresh = fold_and_assign_refs(&root, &mut reg);
    let matched = RefRegistry::match_fresh(&bound, &fresh).unwrap();
    assert_eq!(matched.fingerprint.runtime_id, Evidence::Known(vec![42, 99]));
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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
    );
    root1.children.push(raw_ctrl(
        "button",
        "Delete Account",
        "btnDelete",
        vec![1, 10],
        true,
        Rect { left: 10, top: 10, right: 120, bottom: 50 },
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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
    );
    root.children.push(raw_ctrl(
        "button",
        "Apply",
        "btnApply",
        vec![1, 10],
        true,
        Rect { left: 20, top: 20, right: 120, bottom: 60 },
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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
    );
    root2.children.push(raw_ctrl(
        "button",
        "Apply",
        "btnApply",
        vec![1, 50],
        true,
        Rect { left: 22, top: 22, right: 122, bottom: 62 },
    ));
    root2.children.push(raw_ctrl(
        "button",
        "Apply",
        "btnApply",
        vec![1, 51],
        true,
        Rect { left: 24, top: 24, right: 124, bottom: 64 },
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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
    );
    root.children.push(raw_ctrl(
        "button",
        "Save Draft",
        "btnSaveDraft",
        vec![1, 10],
        true,
        Rect { left: 20, top: 20, right: 120, bottom: 60 },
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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
    );
    wrapper.children.push(raw_ctrl(
        "button",
        "OK",
        "btnOk",
        vec![1, 2],
        true,
        Rect { left: 10, top: 10, right: 90, bottom: 40 },
    ));
    let mut root = raw_ctrl(
        "window",
        "Dialog",
        "",
        vec![1, 1],
        true,
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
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
        Rect { left: 0, top: 0, right: 1200, bottom: 800 },
    );
    for i in 0..100 {
        root.children.push(raw_ctrl(
            "button",
            &format!("中文操作按钮名称_{i}"),
            &format!("btn_{i}"),
            vec![1, i + 1],
            true,
            Rect { left: 10, top: i * 30, right: 200, bottom: i * 30 + 25 },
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
        Rect { left: 10, top: 10, right: 200, bottom: 40 },
    );
    pwd.is_password = Evidence::Known(true);
    let mut root = raw_ctrl(
        "window",
        "Login",
        "",
        vec![1, 1],
        true,
        Rect { left: 0, top: 0, right: 600, bottom: 400 },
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
    let win_rect = Rect { left: 616, top: 328, right: 2054, bottom: 1406 };
    let mut root = raw_ctrl("window", "微信", "", vec![1, 1], true, win_rect);
    root.children.push(raw_ctrl(
        "pane",
        "MMUIRenderSubWindowHW",
        "",
        vec![1, 2],
        true,
        Rect { left: 627, top: 328, right: 2043, bottom: 1395 },
    ));
    let flat = fold_and_assign_refs(&root, &mut reg);
    let score = compute_uia_quality_score(win_rect, &flat, false);
    assert!(score < BudgetConfig::default().quality_threshold);
}

#[test]
fn quality_score_excludes_titlebar_chrome_on_opaque_canvas() {
    let mut reg = RefRegistry::new();
    let win_rect = Rect { left: 160, top: 140, right: 942, bottom: 716 };
    let mut root = raw_ctrl("window", "Opaque Canvas", "", vec![1, 1], true, win_rect);
    root.children.push(raw_ctrl(
        "pane",
        "",
        "opaqueCanvas",
        vec![1, 2],
        true,
        Rect { left: 191, top: 205, right: 911, bottom: 685 },
    ));
    let mut tb = raw_ctrl(
        "titlebar",
        "",
        "",
        vec![1, 3],
        true,
        Rect { left: 195, top: 143, right: 931, bottom: 185 },
    );
    tb.children.push(raw_ctrl("button", "最小化", "", vec![1, 4], false, Rect { left: 720, top: 141, right: 791, bottom: 185 }));
    tb.children.push(raw_ctrl("button", "最大化", "", vec![1, 5], false, Rect { left: 791, top: 141, right: 861, bottom: 185 }));
    tb.children.push(raw_ctrl("button", "关闭", "", vec![1, 6], false, Rect { left: 861, top: 141, right: 932, bottom: 185 }));
    root.children.push(tb);

    let flat = fold_and_assign_refs(&root, &mut reg);
    let score = compute_uia_quality_score(win_rect, &flat, false);
    assert!(score < BudgetConfig::default().quality_threshold);
}

#[test]
fn quality_score_passes_real_client_controls() {
    let mut reg = RefRegistry::new();
    let win_rect = Rect { left: 0, top: 0, right: 800, bottom: 600 };
    let mut root = raw_ctrl("window", "Form", "", vec![1, 1], true, win_rect);
    for i in 0..4 {
        root.children.push(raw_ctrl(
            "button",
            &format!("Btn{i}"),
            &format!("b{i}"),
            vec![1, i + 2],
            true,
            Rect { left: 20 + i * 100, top: 100, right: 100 + i * 100, bottom: 140 },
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
        Rect { left: 0, top: 0, right: 800, bottom: 600 },
    );
    root.children.push(raw_ctrl(
        "button",
        "Save Draft",
        "btnSave",
        vec![1, 2],
        true,
        Rect { left: 20, top: 20, right: 120, bottom: 50 },
    ));
    root.children.push(raw_ctrl(
        "text",
        "Save status label",
        "lblSave",
        vec![1, 3],
        false,
        Rect { left: 20, top: 60, right: 200, bottom: 80 },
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
    };
    let hash = IdempotencyJournal::compute_request_hash(&req);
    assert!(matches!(journal.check("op-1001", &hash).unwrap(), JournalCheck::Proceed));

    let receipt = ActionReceipt {
        status: ActionStatus::Verified,
        ref_id: "e5".into(),
        epoch: 1,
        channel: "uia_invoke".into(),
        detail: "invoked".into(),
        error: None,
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
    };
    let req2 = ActRequest {
        ref_id: "e6".into(),
        action: ActionKind::Click,
        idempotency_key: Some("op-dup".into()),
        allow_pointer_fallback: false,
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
    };
    journal.record("op-dup", &h1, &receipt).unwrap();

    let err = journal.check("op-dup", &h2).unwrap_err();
    assert_eq!(err.code, ErrorCode::IdempotencyKeyConflict);
    assert_eq!(err.disposition, ErrorDisposition::InspectBeforeRetry);
}

#[test]
fn sqlite_journal_persists_across_reopen_in_wal_mode() {
    let tmp = std::env::temp_dir().join(format!(
        "winpercept_journal_test_{}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);

    let req = ActRequest {
        ref_id: "e9".into(),
        action: ActionKind::SetValue { text: "hello".into() },
        idempotency_key: Some("persist-key".into()),
        allow_pointer_fallback: false,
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
    let wreq = WorkerRequest::ExecuteAction {
        hwnd: 0x1234,
        fingerprint: ElementFingerprint {
            runtime_id: Evidence::Known(vec![42, 7]),
            automation_id: Evidence::Known("btnSave".into()),
            role: "button".into(),
            name: Evidence::Known("Save".into()),
            path: "0/button[0]".into(),
            rect: Rect { left: 10, top: 20, right: 110, bottom: 60 },
        },
        action: ActionKind::Click,
        allow_pointer_fallback: false,
    };
    let json = serde_json::to_string(&wreq).unwrap();
    let back: WorkerRequest = serde_json::from_str(&json).unwrap();
    assert!(matches!(back, WorkerRequest::ExecuteAction { hwnd: 0x1234, .. }));

    let wres = WorkerResponse::ActionExecuted {
        channel: "uia_invoke".into(),
        verified_by_readback: true,
        detail: "ok".into(),
    };
    let rjson = serde_json::to_string(&wres).unwrap();
    let rback: WorkerResponse = serde_json::from_str(&rjson).unwrap();
    assert!(matches!(rback, WorkerResponse::ActionExecuted { verified_by_readback: true, .. }));

    let dreq = DaemonRequest::Observe {
        target: WindowTarget::TitleContains("Trap Fixture".into()),
        max_bytes: Some(2048),
        max_nodes: Some(20),
    };
    let djson = serde_json::to_string(&dreq).unwrap();
    let dback: DaemonRequest = serde_json::from_str(&djson).unwrap();
    assert!(matches!(dback, DaemonRequest::Observe { .. }));
}
