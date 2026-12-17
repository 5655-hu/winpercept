use super::*;
use crate::worker::InProcessMtaWorker;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use wp_core::evidence::Evidence;
use wp_core::policy::PolicyProfile;
use wp_core::protocol::{
    ActionKind, BatchRequest, BatchStep, EffectWitness, ExpectCondition, QueryFilter, RawNode,
    Rect, WaitCondition, WaitForRequest, WitnessConfidence,
};

struct MockState {
    windows: Vec<WindowSummary>,
    tree: RawNode,
    execute_calls: AtomicUsize,
    walk_calls: AtomicUsize,
    fail_second_click: bool,
    fail_with_secret_error: bool,
    expect_unmet: bool,
}

struct MockWorker {
    state: Arc<Mutex<MockState>>,
    frozen: Arc<AtomicBool>,
}

impl WorkerClient for MockWorker {
    fn execute(&self, req: WorkerRequest, _timeout: Duration) -> WorkerResponse {
        let st = self.state.lock().unwrap();
        match req {
            WorkerRequest::ListWindows => WorkerResponse::Windows {
                windows: st.windows.clone(),
            },
            WorkerRequest::CheckWindowGates { hwnd } => {
                let proc_name = st
                    .windows
                    .iter()
                    .find(|w| w.hwnd == hwnd)
                    .map(|w| w.process_name.clone())
                    .unwrap_or_else(|| "test.exe".into());
                WorkerResponse::WindowGatesChecked {
                    uipi_ok: true,
                    desktop_name: "Default".into(),
                    process_name: proc_name,
                    detail: "desktop=Default; integrity_ok".into(),
                }
            }
            WorkerRequest::WatchWindow { hwnd } => WorkerResponse::WatchUpdated {
                watched_hwnds: vec![hwnd],
            },
            WorkerRequest::UnwatchWindow { .. } => WorkerResponse::WatchUpdated {
                watched_hwnds: vec![],
            },
            WorkerRequest::WalkWindow { target, .. } => {
                st.walk_calls.fetch_add(1, Ordering::SeqCst);
                let win = match target {
                    WindowTarget::Hwnd(h) => st.windows.iter().find(|w| w.hwnd == h).cloned(),
                    WindowTarget::TitleContains(s) => st
                        .windows
                        .iter()
                        .find(|w| w.title.to_lowercase().contains(&s.to_lowercase()))
                        .cloned(),
                };
                match win {
                    Some(window) => WorkerResponse::WindowTree {
                        window,
                        root: st.tree.clone(),
                        visited: 5,
                        timed_out: false,
                        elapsed_ms: 2.0,
                    },
                    None => WorkerResponse::Error(WpError::new(
                        ErrorCode::WindowNotFound,
                        "mock window not found",
                    )),
                }
            }
            WorkerRequest::ExecuteAction { .. } => {
                let n = st.execute_calls.fetch_add(1, Ordering::SeqCst);
                if st.fail_with_secret_error {
                    return WorkerResponse::Error(
                        WpError::new(
                            ErrorCode::ActionUnsupported,
                            "action failed near sk-test1234567890abcdefghijklmnop",
                        )
                        .with_details("auth=Bearer abcdef1234567890_token_xyz"),
                    );
                }
                if st.fail_second_click && n == 1 {
                    return WorkerResponse::Error(WpError::new(
                        ErrorCode::TargetOccluded,
                        "mock G5 occlusion",
                    ));
                }
                if st.expect_unmet {
                    return WorkerResponse::ActionExecuted {
                        channel: "uia_invoke".into(),
                        verified_by_readback: false,
                        detail: "expect condition unmet".into(),
                        witness: Some(EffectWitness {
                            verified: false,
                            confidence: WitnessConfidence::None,
                            signals: vec!["expect_unmet".into()],
                            settle_elapsed_ms: 45,
                        }),
                    };
                }
                WorkerResponse::ActionExecuted {
                    channel: "uia_invoke".into(),
                    verified_by_readback: true,
                    detail: "ok".into(),
                    witness: Some(EffectWitness {
                        verified: true,
                        confidence: WitnessConfidence::High,
                        signals: vec!["value_changed".into()],
                        settle_elapsed_ms: 42,
                    }),
                }
            }
            WorkerRequest::WaitForEvents { timeout_ms, .. } => {
                drop(st);
                if timeout_ms > 0 {
                    std::thread::sleep(Duration::from_millis(timeout_ms.min(25)));
                }
                WorkerResponse::Events {
                    events: vec![],
                    latest_seq: 1,
                    dirty: false,
                    last_location_change_ms: None,
                    aborted_by_takeover: self.frozen.load(Ordering::Acquire),
                }
            }
            WorkerRequest::HitTest5Pt { .. } => WorkerResponse::HitTestResult {
                hwnd_matches: 5,
                uia_matches: 5,
                occluder_title: None,
                max_drift_x: 0,
                max_drift_y: 0,
            },
        }
    }
}

fn raw_node(role: &str, name: &str, aid: &str, rid: Vec<i32>, pwd: bool) -> RawNode {
    RawNode {
        runtime_id: Evidence::Known(rid),
        role: role.into(),
        name: Evidence::from_string(name.into()),
        automation_id: Evidence::from_string(aid.into()),
        class_name: Evidence::Known("Ctrl".into()),
        value: Evidence::Absent,
        toggle_state: Evidence::Absent,
        is_enabled: Evidence::Known(true),
        is_offscreen: Evidence::Known(false),
        is_focusable: Evidence::Known(true),
        is_password: Evidence::Known(pwd),
        rect: Rect { left: 10, top: 10, right: 110, bottom: 40 },
        children: vec![],
    }
}

fn make_engine(state: Arc<Mutex<MockState>>, profile: PolicyProfile) -> (DaemonEngine, Arc<TakeoverController>) {
    let mut cfg = RuntimeConfig::default();
    cfg.profile = profile;
    let frozen = Arc::new(AtomicBool::new(false));
    let tracker = Arc::new(ModifierTracker::new());
    let (_w, wake) = InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
    let tk = Arc::new(TakeoverController::new(250, 40, Arc::clone(&frozen), tracker, wake));
    let worker = Box::new(MockWorker {
        state,
        frozen: Arc::clone(&frozen),
    });
    let journal = IdempotencyJournal::open_in_memory().unwrap();
    let engine = DaemonEngine::with_worker(journal, cfg, worker, Arc::clone(&tk));
    (engine, tk)
}

fn sample_state() -> Arc<Mutex<MockState>> {
    let mut root = raw_node("window", "App sk-test1234567890abcdefghijklmnop", "", vec![1, 1], false);
    root.children.push(raw_node("edit", "Pass", "txtPwd", vec![1, 2], true));
    root.children.push(raw_node("button", "Save", "btnSave", vec![1, 3], false));
    root.children.push(raw_node("button", "Delete", "btnDel", vec![1, 4], false));
    Arc::new(Mutex::new(MockState {
        windows: vec![
            WindowSummary {
                hwnd: 0x100,
                pid: 10,
                process_name: "app.exe".into(),
                title: "App sk-test1234567890abcdefghijklmnop".into(),
                class_name: "Win".into(),
                dpi: 96,
                awareness: "PM_AWARE".into(),
                rect: Rect { left: 0, top: 0, right: 800, bottom: 600 },
            },
            WindowSummary {
                hwnd: 0x200,
                pid: 20,
                process_name: "KeePass.exe".into(),
                title: "MyVault.kdbx".into(),
                class_name: "Win".into(),
                dpi: 96,
                awareness: "PM_AWARE".into(),
                rect: Rect { left: 0, top: 0, right: 600, bottom: 400 },
            },
        ],
        tree: root,
        execute_calls: AtomicUsize::new(0),
        walk_calls: AtomicUsize::new(0),
        fail_second_click: false,
        fail_with_secret_error: false,
        expect_unmet: false,
    }))
}

#[test]
fn daemon_3layer_pii_redaction_and_privacy_app_blocking() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    let DaemonResponse::DesktopList(list) = eng.handle(DaemonRequest::DesktopList) else {
        panic!("expected DesktopList");
    };
    assert!(!list[0].title.contains("sk-test"));
    assert!(list[0].title.contains("[REDACTED:SECRET]"));
    assert_eq!(list[1].title, "[REDACTED:SENSITIVE_APP]");

    let blocked = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x200),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    });
    match blocked {
        DaemonResponse::Error(e) => assert_eq!(e.code, ErrorCode::PrivacyAppBlocked),
        other => panic!("expected PrivacyAppBlocked, got {other:?}"),
    }

    let DaemonResponse::Observe(obs) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    }) else {
        panic!("expected Observe");
    };
    assert!(!obs.compact_text.contains("sk-test"));
    assert!(obs.compact_text.contains("[REDACTED:PASSWORD]"));
    assert_eq!(obs.mode_used, "full");
}

#[test]
fn daemon_policy_consent_and_expect_unmet_maps_to_unknown() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    let DaemonResponse::Observe(obs) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    }) else {
        panic!();
    };
    let DaemonResponse::Query(q_del) = eng.handle(DaemonRequest::Query {
        snapshot_id: None,
        filter: QueryFilter {
            automation_id: Some("btnDel".into()),
            ..Default::default()
        },
    }) else {
        panic!();
    };
    let del_ref = q_del.ref_ids[0].clone();

    // Missing consent token must refuse BEFORE calling worker ExecuteAction
    let DaemonResponse::Act(refused) = eng.handle(DaemonRequest::Act(ActRequest {
        ref_id: del_ref.clone(),
        action: ActionKind::Click,
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    })) else {
        panic!();
    };
    assert_eq!(refused.status, ActionStatus::Refused);
    let consent_err = refused.error.as_ref().unwrap();
    assert_eq!(consent_err.code, ErrorCode::ConsentRequired);
    assert_eq!(
        consent_err.details.as_deref(),
        Some(format!("expected_consent_token={}:{}:click", obs.snapshot_id, del_ref).as_str())
    );
    assert_eq!(st.lock().unwrap().execute_calls.load(Ordering::SeqCst), 0);

    // Valid consent token + expect_unmet -> ActionStatus::Unknown
    st.lock().unwrap().expect_unmet = true;
    let tok = format!("{}:{}:click", obs.snapshot_id, del_ref);
    let DaemonResponse::Act(unk) = eng.handle(DaemonRequest::Act(ActRequest {
        ref_id: del_ref,
        action: ActionKind::Click,
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: Some(ExpectCondition::AnyUiChange),
        settle_ms: None,
        consent_token: Some(tok),
        force_pointer: false,
    })) else {
        panic!();
    };
    assert_eq!(unk.status, ActionStatus::Unknown);
}

#[test]
fn daemon_batch_stop_on_error_wait_for_takeover_and_resume_invalidation() {
    let st = sample_state();
    st.lock().unwrap().fail_second_click = true;
    let (mut eng, tk) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    let _ = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    });
    let DaemonResponse::Query(q_save) = eng.handle(DaemonRequest::Query {
        snapshot_id: None,
        filter: QueryFilter {
            automation_id: Some("btnSave".into()),
            ..Default::default()
        },
    }) else {
        panic!();
    };
    let save_ref = q_save.ref_ids[0].clone();

    let DaemonResponse::Batch(b) = eng.handle(DaemonRequest::Batch(BatchRequest {
        steps: vec![
            BatchStep::Act(ActRequest {
                ref_id: save_ref.clone(),
                action: ActionKind::Click,
                idempotency_key: None,
                allow_pointer_fallback: false,
                expect: None,
                settle_ms: None,
                consent_token: None,
                force_pointer: false,
            }),
            BatchStep::Act(ActRequest {
                ref_id: save_ref.clone(),
                action: ActionKind::Click,
                idempotency_key: None,
                allow_pointer_fallback: false,
                expect: None,
                settle_ms: None,
                consent_token: None,
                force_pointer: false,
            }),
            BatchStep::Act(ActRequest {
                ref_id: save_ref.clone(),
                action: ActionKind::Click,
                idempotency_key: None,
                allow_pointer_fallback: false,
                expect: None,
                settle_ms: None,
                consent_token: None,
                force_pointer: false,
            }),
        ],
        stop_on_error: true,
        idempotency_key: Some("b-stop".into()),
        max_steps: None,
    })) else {
        panic!();
    };
    assert_eq!(b.status, ActionStatus::Refused);
    assert_eq!(b.completed_steps, 1);
    assert_eq!(b.failed_step_index, Some(1));
    assert_eq!(st.lock().unwrap().execute_calls.load(Ordering::SeqCst), 2);
    assert!(b.delta_compact.as_ref().map(|s| s.len() <= 1200).unwrap_or(true));

    // Trigger takeover -> wait_for aborts immediately with freeze_latency_ms
    tk.trigger_kill_switch();
    let DaemonResponse::WaitFor(wf) = eng.handle(DaemonRequest::WaitFor(WaitForRequest {
        target: Some(WindowTarget::Hwnd(0x100)),
        condition: WaitCondition::UiIdle { quiet_ms: 50 },
        timeout_ms: Some(500),
    })) else {
        panic!();
    };
    assert!(!wf.satisfied);
    assert!(wf.freeze_latency_ms.is_some());
    assert_eq!(wf.error.unwrap().code, ErrorCode::UserTakeoverActive);

    // Resume invalidates all prior refs
    let DaemonResponse::SessionStatus(ss) = eng.handle(DaemonRequest::SessionControl {
        action: SessionAction::Resume,
    }) else {
        panic!();
    };
    assert!(!ss.takeover_active);
    let DaemonResponse::Error(err) = eng.handle(DaemonRequest::Act(ActRequest {
        ref_id: save_ref,
        action: ActionKind::Click,
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    })) else {
        panic!();
    };
    assert_eq!(err.code, ErrorCode::RefTombstoned);
}

#[test]
fn daemon_observe_diff_preserves_refs_and_auto_resets_above_60_percent() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    // No baseline yet -> full_replaced
    let DaemonResponse::Observe(obs1) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Diff,
    }) else {
        panic!();
    };
    assert_eq!(obs1.mode_used, "full_replaced");

    // Small change -> diff mode <= 1200B
    {
        let mut g = st.lock().unwrap();
        g.tree.children[1].name = Evidence::Known("Save *".into());
    }
    let DaemonResponse::Observe(obs2) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Diff,
    }) else {
        panic!();
    };
    assert_eq!(obs2.mode_used, "diff");
    assert!(obs2.bytes_used <= 1200);

    // >60% change -> full_replaced
    {
        let mut g = st.lock().unwrap();
        g.tree.children.clear();
        for i in 0..8 {
            g.tree.children.push(raw_node(
                "button",
                &format!("NewBtn{i}"),
                &format!("nb{i}"),
                vec![2, i + 10],
                false,
            ));
        }
    }
    let DaemonResponse::Observe(obs3) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Diff,
    }) else {
        panic!();
    };
    assert_eq!(obs3.mode_used, "full_replaced");
}

#[test]
fn daemon_scrubs_secrets_in_action_receipt_error_message_and_details() {
    let st = sample_state();
    st.lock().unwrap().fail_with_secret_error = true;
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    let _ = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    });
    let DaemonResponse::Query(q_save) = eng.handle(DaemonRequest::Query {
        snapshot_id: None,
        filter: QueryFilter {
            automation_id: Some("btnSave".into()),
            ..Default::default()
        },
    }) else {
        panic!();
    };
    let save_ref = q_save.ref_ids[0].clone();

    let DaemonResponse::Act(receipt) = eng.handle(DaemonRequest::Act(ActRequest {
        ref_id: save_ref,
        action: ActionKind::Click,
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    })) else {
        panic!();
    };
    assert_eq!(receipt.status, ActionStatus::Refused);
    assert!(!receipt.detail.contains("sk-test1234567890abcdefghijklmnop"));
    assert!(receipt.detail.contains("[REDACTED:SECRET]"));
    let err = receipt.error.expect("expected scrubbed error");
    assert!(!err.message.contains("sk-test1234567890abcdefghijklmnop"));
    assert!(err.message.contains("[REDACTED:SECRET]"));
    let details = err.details.expect("expected scrubbed details");
    assert!(!details.contains("abcdef1234567890_token_xyz"));
    assert!(details.contains("[REDACTED:SECRET]"));
}

#[test]
fn daemon_wait_for_control_appear_sleeps_on_condvar_without_75ms_walk_spam() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    // Wait 250ms with zero UI events; should evaluate only once (initial) and NOT spam WalkWindow every 75ms.
    let DaemonResponse::WaitFor(wf) = eng.handle(DaemonRequest::WaitFor(WaitForRequest {
        target: Some(WindowTarget::Hwnd(0x100)),
        condition: WaitCondition::ControlAppear {
            filter: QueryFilter {
                name_contains: Some("NONEXISTENT".into()),
                ..Default::default()
            },
        },
        timeout_ms: Some(250),
    })) else {
        panic!();
    };
    assert!(!wf.satisfied);
    assert_eq!(st.lock().unwrap().walk_calls.load(Ordering::SeqCst), 1);
}
