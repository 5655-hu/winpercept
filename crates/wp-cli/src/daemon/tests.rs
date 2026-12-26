use super::*;
use crate::worker::InProcessMtaWorker;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use wp_core::evidence::Evidence;
use wp_core::policy::{PolicyEngine, PolicyProfile};
use wp_core::protocol::{
    ActionKind, BatchRequest, BatchStep, ChannelKind, ChannelOpRequest, ChannelResponse,
    EffectWitness, ExpectCondition, InspectVisualRequest, QueryFilter, RawNode, Rect,
    VisualActRequest, VisualActionRequest, VisualCaptureData, VisualCaptureRequest, WaitCondition,
    WaitForRequest, WitnessConfidence,
};
use wp_core::visual::{VisualMark, VisualStage};

struct MockState {
    windows: Vec<WindowSummary>,
    tree: RawNode,
    execute_calls: AtomicUsize,
    walk_calls: AtomicUsize,
    capture_calls: AtomicUsize,
    visual_exec_calls: AtomicUsize,
    fail_second_click: bool,
    fail_with_secret_error: bool,
    expect_unmet: bool,
    fail_walk_opaque: bool,
    return_unchanged_when_clean: bool,
    visual_expect_unmet: bool,
    last_capture_req: Option<VisualCaptureRequest>,
    last_visual_action_req: Option<VisualActionRequest>,
    visual_marks_override: Option<Vec<VisualMark>>,
    visual_password_rects_override: Option<Vec<Rect>>,
    visual_tile_dhashes_override: Option<Vec<u64>>,
}

struct MockWorker {
    state: Arc<Mutex<MockState>>,
    frozen: Arc<AtomicBool>,
}

impl WorkerClient for MockWorker {
    fn execute(&self, req: WorkerRequest, _timeout: Duration) -> WorkerResponse {
        let mut st = self.state.lock().unwrap();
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
            WorkerRequest::WalkWindow {
                target,
                clean_check,
                ..
            } => {
                st.walk_calls.fetch_add(1, Ordering::SeqCst);
                if st.fail_walk_opaque {
                    return WorkerResponse::Error(WpError::new(
                        ErrorCode::WindowNotFound,
                        "opaque window UIA unavailable",
                    ));
                }
                let win = match target {
                    WindowTarget::Hwnd(h) => st.windows.iter().find(|w| w.hwnd == h).cloned(),
                    WindowTarget::TitleContains(s) => st
                        .windows
                        .iter()
                        .find(|w| w.title.to_lowercase().contains(&s.to_lowercase()))
                        .cloned(),
                    WindowTarget::Foreground => {
                        st.windows.iter().find(|w| w.is_foreground).cloned()
                    }
                };
                match win {
                    Some(window) => {
                        if st.return_unchanged_when_clean {
                            if let Some(chk) = clean_check {
                                if window.title == chk.expected_title
                                    && window.rect == chk.expected_rect
                                    && window.dpi == chk.expected_dpi
                                    && window.is_foreground == chk.expected_foreground
                                {
                                    return WorkerResponse::WindowTreeUnchanged {
                                        window,
                                        elapsed_ms: 0.15,
                                    };
                                }
                            }
                        }
                        WorkerResponse::WindowTree {
                            window,
                            root: st.tree.clone(),
                            visited: 5,
                            timed_out: false,
                            elapsed_ms: 2.0,
                            a11y_backend: Some("uia3".into()),
                        }
                    }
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
            WorkerRequest::Ping => WorkerResponse::Pong {
                pid: std::process::id(),
            },
            WorkerRequest::CaptureVisual(cap_req) => {
                st.capture_calls.fetch_add(1, Ordering::SeqCst);
                st.last_capture_req = Some(cap_req.clone());
                let marks = st.visual_marks_override.clone().unwrap_or_else(|| {
                    vec![
                        VisualMark {
                            id: "v1".into(),
                            text: "Submit sk-test1234567890abcdefghijklmnop".into(),
                            rect: Rect {
                                left: 40,
                                top: 80,
                                right: 160,
                                bottom: 120,
                            },
                            dhash: 0xAA01,
                            source: Some("ocr".into()),
                            confidence: Some(0.9),
                        },
                        VisualMark {
                            id: "v2".into(),
                            text: "Delete".into(),
                            rect: Rect {
                                left: 180,
                                top: 80,
                                right: 280,
                                bottom: 120,
                            },
                            dhash: 0xBB02,
                            source: Some("ocr".into()),
                            confidence: Some(0.9),
                        },
                    ]
                });
                let (image_b64, image_mime) = if cap_req.stage.is_image_stage() {
                    (Some("iVBORw0KGgo=".into()), Some("image/png".into()))
                } else {
                    (None, None)
                };
                WorkerResponse::VisualCaptured(VisualCaptureData {
                    hwnd: cap_req.hwnd,
                    stage: cap_req.stage,
                    dpi: 96,
                    roi_phys: cap_req.roi.unwrap_or(Rect {
                        left: 0,
                        top: 0,
                        right: 800,
                        bottom: 600,
                    }),
                    win_rect: Some(Rect {
                        left: 0,
                        top: 0,
                        right: 800,
                        bottom: 600,
                    }),
                    roi_dhash: 0x1234_5678_9ABC_DEF0,
                    marks,
                    password_rects_phys: st
                        .visual_password_rects_override
                        .clone()
                        .unwrap_or_default(),
                    roi_tile_dhashes: st.visual_tile_dhashes_override.clone().unwrap_or_default(),
                    image_b64,
                    image_mime,
                    elapsed_ms: 4.2,
                })
            }
            WorkerRequest::ExecuteVisualAction(va_req) => {
                st.visual_exec_calls.fetch_add(1, Ordering::SeqCst);
                st.last_visual_action_req = Some(va_req);
                if st.visual_expect_unmet {
                    return WorkerResponse::ActionExecuted {
                        channel: "visual_pointer".into(),
                        verified_by_readback: false,
                        detail: "expect_unmet".into(),
                        witness: Some(EffectWitness {
                            verified: false,
                            confidence: WitnessConfidence::None,
                            signals: vec!["expect_unmet".into()],
                            settle_elapsed_ms: 50,
                        }),
                    };
                }
                WorkerResponse::ActionExecuted {
                    channel: "visual_pointer".into(),
                    verified_by_readback: true,
                    detail: "visual click ok".into(),
                    witness: Some(EffectWitness {
                        verified: true,
                        confidence: WitnessConfidence::LowVisualOnly,
                        signals: vec!["roi_dhash_changed".into()],
                        settle_elapsed_ms: 48,
                    }),
                }
            }
            WorkerRequest::WindowAction { action, .. } => WorkerResponse::ActionExecuted {
                channel: match action {
                    wp_core::protocol::WindowActionKind::Close => "win32_wm_close".into(),
                    wp_core::protocol::WindowActionKind::CloseTab => "send_input_close_tab".into(),
                },
                verified_by_readback: true,
                detail: format!("mock window action {} ok", action.as_str()),
                witness: Some(EffectWitness {
                    verified: true,
                    confidence: WitnessConfidence::High,
                    signals: vec!["window_closed".into()],
                    settle_elapsed_ms: 25,
                }),
            },
            WorkerRequest::Channel { req: ch_req, .. } => {
                let channel = match &ch_req {
                    ChannelRequest::Sys(_) => ChannelKind::Sys,
                    ChannelRequest::Excel(_) => ChannelKind::ExcelCom,
                    ChannelRequest::Office(_) => ChannelKind::OfficeCom,
                    ChannelRequest::Cdp(_) => ChannelKind::Cdp,
                    ChannelRequest::BrowserExt(_) => ChannelKind::BrowserExt,
                };
                WorkerResponse::Channel(ChannelResponse {
                    channel,
                    ok: true,
                    summary: "mock channel ok sk-test1234567890abcdefghijklmnop".into(),
                    data: serde_json::json!({ "ok": true }),
                    elapsed_ms: 1.5,
                })
            }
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
        rect: Rect {
            left: 10,
            top: 10,
            right: 110,
            bottom: 40,
        },
        children: vec![],
    }
}

fn make_engine(
    state: Arc<Mutex<MockState>>,
    profile: PolicyProfile,
) -> (DaemonEngine, Arc<TakeoverController>) {
    let mut cfg = RuntimeConfig::default();
    cfg.profile = profile;
    let frozen = Arc::new(AtomicBool::new(false));
    let tracker = Arc::new(ModifierTracker::new());
    let (_w, wake) =
        InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
    let tk = Arc::new(TakeoverController::new(
        250,
        40,
        Arc::clone(&frozen),
        tracker,
        wake,
    ));
    let worker = Box::new(MockWorker {
        state,
        frozen: Arc::clone(&frozen),
    });
    let journal = IdempotencyJournal::open_in_memory().unwrap();
    let engine = DaemonEngine::with_worker(journal, cfg, worker, Arc::clone(&tk));
    (engine, tk)
}

fn sample_state() -> Arc<Mutex<MockState>> {
    let mut root = raw_node(
        "window",
        "App sk-test1234567890abcdefghijklmnop",
        "",
        vec![1, 1],
        false,
    );
    root.children
        .push(raw_node("edit", "Pass", "txtPwd", vec![1, 2], true));
    root.children
        .push(raw_node("button", "Save", "btnSave", vec![1, 3], false));
    root.children
        .push(raw_node("button", "Delete", "btnDel", vec![1, 4], false));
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
                rect: Rect {
                    left: 0,
                    top: 0,
                    right: 800,
                    bottom: 600,
                },
                is_foreground: true,
            },
            WindowSummary {
                hwnd: 0x200,
                pid: 20,
                process_name: "KeePass.exe".into(),
                title: "MyVault.kdbx".into(),
                class_name: "Win".into(),
                dpi: 96,
                awareness: "PM_AWARE".into(),
                rect: Rect {
                    left: 0,
                    top: 0,
                    right: 600,
                    bottom: 400,
                },
                is_foreground: false,
            },
        ],
        tree: root,
        execute_calls: AtomicUsize::new(0),
        walk_calls: AtomicUsize::new(0),
        capture_calls: AtomicUsize::new(0),
        visual_exec_calls: AtomicUsize::new(0),
        fail_second_click: false,
        fail_with_secret_error: false,
        expect_unmet: false,
        fail_walk_opaque: false,
        return_unchanged_when_clean: false,
        visual_expect_unmet: false,
        last_capture_req: None,
        last_visual_action_req: None,
        visual_marks_override: None,
        visual_password_rects_override: None,
        visual_tile_dhashes_override: None,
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
        Some(
            format!(
                "expected_consent_token={}:{}:click",
                obs.snapshot_id, del_ref
            )
            .as_str()
        )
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
        skip_delta: false,
    })) else {
        panic!();
    };
    assert_eq!(b.status, ActionStatus::Refused);
    assert_eq!(b.completed_steps, 1);
    assert_eq!(b.failed_step_index, Some(1));
    assert_eq!(st.lock().unwrap().execute_calls.load(Ordering::SeqCst), 2);
    assert!(b
        .delta_compact
        .as_ref()
        .map(|s| s.len() <= 1200)
        .unwrap_or(true));

    // skip_delta=true must omit delta_compact and avoid an extra WalkWindow.
    let walks_before = st.lock().unwrap().walk_calls.load(Ordering::SeqCst);
    let DaemonResponse::Batch(b_skip) = eng.handle(DaemonRequest::Batch(BatchRequest {
        steps: vec![BatchStep::Act(ActRequest {
            ref_id: save_ref.clone(),
            action: ActionKind::Click,
            idempotency_key: None,
            allow_pointer_fallback: false,
            expect: None,
            settle_ms: None,
            consent_token: None,
            force_pointer: false,
        })],
        stop_on_error: true,
        idempotency_key: Some("b-skip-delta".into()),
        max_steps: None,
        skip_delta: true,
    })) else {
        panic!();
    };
    assert!(b_skip.delta_compact.is_none());
    assert_eq!(
        st.lock().unwrap().walk_calls.load(Ordering::SeqCst),
        walks_before
    );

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

    // Clean-diff cache fast-path returns zero changes and preserves active snapshot/refs.
    {
        let mut g = st.lock().unwrap();
        g.return_unchanged_when_clean = true;
    }
    let DaemonResponse::Observe(obs_cached) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Diff,
    }) else {
        panic!();
    };
    assert_eq!(obs_cached.mode_used, "diff");
    assert_eq!(obs_cached.diff_change_ratio, Some(0.0));
    assert_eq!(obs_cached.nodes_emitted, 0);
    assert_eq!(obs_cached.a11y_backend.as_deref(), Some("event_cache"));
    assert_eq!(obs_cached.epoch, obs2.epoch);
    assert!(obs_cached.compact_text.contains("unchanged=true"));
    {
        let mut g = st.lock().unwrap();
        g.return_unchanged_when_clean = false;
    }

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

#[test]
fn daemon_inspect_visual_downgrade_password_rects_and_budget() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    // V2Som with caller_supports_vision=false must downgrade to V1Ocr, keep RefRegistry clean,
    // collect fresh L1 password rects, scrub secrets in marks, and honor max_bytes.
    let DaemonResponse::InspectVisual(vis) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x100),
            stage: VisualStage::V2Som,
            roi: None,
            caller_supports_vision: false,
            max_bytes: Some(90),
        }))
    else {
        panic!("expected InspectVisual");
    };
    assert_eq!(vis.stage, VisualStage::V1Ocr);
    assert!(vis.image_b64.is_none());
    assert!(vis.image_mime.is_none());
    assert_eq!(eng.registry().live_count(), 0);
    assert!(vis.bytes_used <= 90);
    assert_eq!(vis.compact_text.len(), vis.bytes_used);
    assert!(!vis.marks[0].text.contains("sk-test"));
    assert!(vis.marks[0].text.contains("[REDACTED:SECRET]"));
    assert_eq!(
        st.lock()
            .unwrap()
            .last_capture_req
            .as_ref()
            .unwrap()
            .password_rects
            .len(),
        1
    );

    // Opaque window where UIA walk fails still falls back cleanly with empty password_rects.
    st.lock().unwrap().fail_walk_opaque = true;
    let DaemonResponse::InspectVisual(vis2) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x100),
            stage: VisualStage::V1Ocr,
            roi: None,
            caller_supports_vision: false,
            max_bytes: None,
        }))
    else {
        panic!("expected InspectVisual");
    };
    assert_eq!(vis2.stage, VisualStage::V1Ocr);
    assert!(st
        .lock()
        .unwrap()
        .last_capture_req
        .as_ref()
        .unwrap()
        .password_rects
        .is_empty());
}

#[test]
fn daemon_visual_circuit_breaker_trips_and_resets_on_verified_act_and_resume() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    let mut last_cap = String::new();
    for _ in 0..3 {
        let DaemonResponse::InspectVisual(v) =
            eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
                target: WindowTarget::Hwnd(0x100),
                stage: VisualStage::V2Som,
                roi: None,
                caller_supports_vision: true,
                max_bytes: None,
            }))
        else {
            panic!("expected V2Som");
        };
        assert_eq!(v.stage, VisualStage::V2Som);
        assert!(v.image_b64.is_some());
        last_cap = v.capture_id;
    }

    // 4th consecutive image call trips VisualCircuitOpen BEFORE invoking CaptureVisual.
    let DaemonResponse::Error(err) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x100),
            stage: VisualStage::V2Som,
            roi: None,
            caller_supports_vision: true,
            max_bytes: None,
        }))
    else {
        panic!("expected VisualCircuitOpen");
    };
    assert_eq!(err.code, ErrorCode::VisualCircuitOpen);
    assert_eq!(st.lock().unwrap().capture_calls.load(Ordering::SeqCst), 3);

    // Verified visual_act resets the breaker so V2Som succeeds again.
    let DaemonResponse::Act(act_ok) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: last_cap,
        mark_id: Some("v1".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: None,
        settle_ms: None,
        expect: Some(ExpectCondition::AnyUiChange),
        consent_token: None,
    })) else {
        panic!("expected Act");
    };
    assert_eq!(act_ok.status, ActionStatus::Verified);

    let DaemonResponse::InspectVisual(v4) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x100),
            stage: VisualStage::V2Som,
            roi: None,
            caller_supports_vision: true,
            max_bytes: None,
        }))
    else {
        panic!("expected V2Som after breaker reset");
    };

    // Resume invalidates active visual capture_id and resets breaker.
    let DaemonResponse::SessionStatus(_) = eng.handle(DaemonRequest::SessionControl {
        action: SessionAction::Resume,
    }) else {
        panic!("expected SessionStatus");
    };
    let DaemonResponse::Error(stale) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: v4.capture_id,
        mark_id: Some("v1".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: None,
        settle_ms: None,
        expect: None,
        consent_token: None,
    })) else {
        panic!("expected CaptureStale after Resume");
    };
    assert_eq!(stale.code, ErrorCode::CaptureStale);
}

#[test]
fn daemon_visual_act_one_use_consent_and_idempotency() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    let DaemonResponse::InspectVisual(vis) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x100),
            stage: VisualStage::V2Som,
            roi: None,
            caller_supports_vision: true,
            max_bytes: None,
        }))
    else {
        panic!("expected InspectVisual");
    };

    // Destructive mark ("Delete") requires consent_token BEFORE consuming capture_id.
    let DaemonResponse::Act(refused) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: vis.capture_id.clone(),
        mark_id: Some("v2".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: Some("va-key-1".into()),
        settle_ms: None,
        expect: None,
        consent_token: None,
    })) else {
        panic!("expected Act refusal");
    };
    assert_eq!(refused.status, ActionStatus::Refused);
    let cerr = refused.error.as_ref().unwrap();
    assert_eq!(cerr.code, ErrorCode::ConsentRequired);
    let expected_tok = format!("{}:v2:click", vis.capture_id);
    assert_eq!(
        cerr.details.as_deref(),
        Some(format!("expected_consent_token={expected_tok}").as_str())
    );
    assert_eq!(
        st.lock().unwrap().visual_exec_calls.load(Ordering::SeqCst),
        0
    );

    // Same capture_id still usable with valid consent_token!
    let DaemonResponse::Act(ok) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: vis.capture_id.clone(),
        mark_id: Some("v2".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: Some("va-key-1".into()),
        settle_ms: None,
        expect: None,
        consent_token: Some(expected_tok),
    })) else {
        panic!("expected Act verified");
    };
    assert_eq!(ok.status, ActionStatus::Verified);
    assert_eq!(
        st.lock()
            .unwrap()
            .last_visual_action_req
            .as_ref()
            .unwrap()
            .expected_win_rect,
        Some(Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600
        })
    );

    // One-use capture_id replay without idempotency_key fails with CaptureStale.
    let DaemonResponse::Error(stale) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: vis.capture_id.clone(),
        mark_id: Some("v1".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: None,
        settle_ms: None,
        expect: None,
        consent_token: None,
    })) else {
        panic!("expected CaptureStale");
    };
    assert_eq!(stale.code, ErrorCode::CaptureStale);

    // Idempotency replay returns cached receipt without executing worker again.
    let DaemonResponse::Act(replay) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: vis.capture_id.clone(),
        mark_id: Some("v2".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: Some("va-key-1".into()),
        settle_ms: None,
        expect: None,
        consent_token: None,
    })) else {
        panic!("expected IdempotentReplay");
    };
    assert_eq!(replay.status, ActionStatus::IdempotentReplay);
    assert_eq!(
        st.lock().unwrap().visual_exec_calls.load(Ordering::SeqCst),
        1
    );

    // Idempotency key conflict with different payload returns IdempotencyKeyConflict.
    let DaemonResponse::Error(conflict) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: vis.capture_id,
        mark_id: Some("v1".into()),
        rel_point: None,
        action: ActionKind::Click,
        idempotency_key: Some("va-key-1".into()),
        settle_ms: None,
        expect: None,
        consent_token: None,
    })) else {
        panic!("expected IdempotencyKeyConflict");
    };
    assert_eq!(conflict.code, ErrorCode::IdempotencyKeyConflict);
}

#[test]
fn daemon_channel_op_enforces_takeover_readonly_and_scrubbing() {
    let st = sample_state();
    let (mut eng_ro, _) = make_engine(Arc::clone(&st), PolicyProfile::Readonly);

    // Read-only sys op allowed under Readonly and summary secrets are scrubbed.
    let DaemonResponse::ChannelOp(ok_ro) = eng_ro.handle(DaemonRequest::ChannelOp(
        ChannelOpRequest::new(ChannelRequest::Sys(SysOp::ListProcesses)),
    )) else {
        panic!("expected ChannelOp");
    };
    assert!(ok_ro.ok);
    assert!(!ok_ro.summary.contains("sk-test1234567890abcdefghijklmnop"));
    assert!(ok_ro.summary.contains("[REDACTED:SECRET]"));

    // Mutating channel op denied under Readonly.
    let DaemonResponse::Error(ro_err) = eng_ro.handle(DaemonRequest::ChannelOp(
        ChannelOpRequest::new(ChannelRequest::Sys(SysOp::SetClipboardText {
            text: "hello".into(),
        })),
    )) else {
        panic!("expected PolicyDenied");
    };
    assert_eq!(ro_err.code, ErrorCode::PolicyDenied);

    // Mutating channel op blocked during takeover freeze, rejects alias 'first', and binds origin/nav consent (`WP-047`).
    let (mut eng, tk) = make_engine(Arc::clone(&st), PolicyProfile::Standard);
    let fp_save = r#"{"tag":"button","text":"Save"}"#;
    let fp_delete = r#"{"tag":"button","text":"Delete"}"#;
    eng.set_cdp_context_override(Some(wp_core::protocol::CdpPageGuard {
        origin: "http://127.0.0.1:56658".into(),
        loader_id: "nav-1".into(),
        url: "http://127.0.0.1:56658/app".into(),
        dom_fingerprint: fp_save.into(),
        frame_id: String::new(),
    }));

    let alias_req = ChannelRequest::Cdp(CdpOp::ClickSelector {
        port: Some(9222),
        target_id: "first".into(),
        frame_id: None,
        selector: "#submit".into(),
        input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
    });
    tk.trigger_kill_switch();
    let DaemonResponse::Error(tk_err) = eng.handle(DaemonRequest::ChannelOp(
        ChannelOpRequest::new(alias_req.clone()),
    )) else {
        panic!("expected UserTakeoverActive");
    };
    assert_eq!(tk_err.code, ErrorCode::UserTakeoverActive);

    let _ = eng.handle(DaemonRequest::SessionControl {
        action: SessionAction::Resume,
    });

    // Alias 'first' is rejected under Standard profile.
    let DaemonResponse::Error(alias_err) =
        eng.handle(DaemonRequest::ChannelOp(ChannelOpRequest::new(alias_req)))
    else {
        panic!("expected InvalidRequest for alias target 'first'");
    };
    assert_eq!(alias_err.code, ErrorCode::InvalidRequest);

    let click_req = ChannelRequest::Cdp(CdpOp::ClickSelector {
        port: Some(9222),
        target_id: "TID1".into(),
        frame_id: None,
        selector: "#submit".into(),
        input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
    });
    let expected_tok = wp_core::policy::PolicyEngine::expected_cdp_bound_consent_scope(
        &click_req,
        "http://127.0.0.1:56658",
        "nav-1",
        "http://127.0.0.1:56658/app",
        fp_save,
    )
    .unwrap();

    // Without consent token -> CONSENT_REQUIRED with origin+nav bound token.
    let DaemonResponse::Error(no_tok) = eng.handle(DaemonRequest::ChannelOp(
        ChannelOpRequest::new(click_req.clone()),
    )) else {
        panic!("expected ConsentRequired without token");
    };
    assert_eq!(no_tok.code, ErrorCode::ConsentRequired);
    assert_eq!(
        no_tok.details.as_deref(),
        Some(format!("expected_consent_token={expected_tok}").as_str())
    );

    // Mismatched selector token -> CONSENT_REQUIRED.
    let DaemonResponse::Error(bad_tok) = eng.handle(DaemonRequest::ChannelOp(
        ChannelOpRequest::new(click_req.clone())
            .with_consent_token(Some("channel:cdp:click_selector:9222:TID1:#other".into())),
    )) else {
        panic!("expected ConsentRequired on mismatched token");
    };
    assert_eq!(bad_tok.code, ErrorCode::ConsentRequired);

    // Exact origin+nav bound consent token -> allowed and dispatched.
    let DaemonResponse::ChannelOp(cdp_ok) = eng.handle(DaemonRequest::ChannelOp(
        ChannelOpRequest::new(click_req.clone()).with_consent_token(Some(expected_tok.clone())),
    )) else {
        panic!("expected ChannelOp after exact consent token");
    };
    assert!(cdp_ok.ok);
    assert_eq!(cdp_ok.channel, ChannelKind::Cdp);

    // Same token reused after cross-origin navigation -> CONSENT_REQUIRED.
    eng.set_cdp_context_override(Some(wp_core::protocol::CdpPageGuard {
        origin: "http://127.0.0.1:56659".into(),
        loader_id: "nav-1".into(),
        url: "http://127.0.0.1:56659/app".into(),
        dom_fingerprint: fp_save.into(),
        frame_id: String::new(),
    }));
    let DaemonResponse::Error(cross_origin_err) = eng.handle(DaemonRequest::ChannelOp(
        ChannelOpRequest::new(click_req.clone()).with_consent_token(Some(expected_tok.clone())),
    )) else {
        panic!("expected ConsentRequired after cross-origin navigation");
    };
    assert_eq!(cross_origin_err.code, ErrorCode::ConsentRequired);

    // Same token reused after same-document pushState, #hash route, or DOM rewrite -> CONSENT_REQUIRED.
    for drifted in [
        wp_core::protocol::CdpPageGuard {
            origin: "http://127.0.0.1:56658".into(),
            loader_id: "nav-1".into(),
            url: "http://127.0.0.1:56658/admin/delete".into(),
            dom_fingerprint: fp_save.into(),
            frame_id: String::new(),
        },
        wp_core::protocol::CdpPageGuard {
            origin: "http://127.0.0.1:56658".into(),
            loader_id: "nav-1".into(),
            url: "http://127.0.0.1:56658/app#danger".into(),
            dom_fingerprint: fp_save.into(),
            frame_id: String::new(),
        },
        wp_core::protocol::CdpPageGuard {
            origin: "http://127.0.0.1:56658".into(),
            loader_id: "nav-1".into(),
            url: "http://127.0.0.1:56658/app".into(),
            dom_fingerprint: fp_delete.into(),
            frame_id: String::new(),
        },
        wp_core::protocol::CdpPageGuard {
            origin: "http://127.0.0.1:56658".into(),
            loader_id: "none".into(),
            url: "http://127.0.0.1:56658/app".into(),
            dom_fingerprint: fp_save.into(),
            frame_id: String::new(),
        },
    ] {
        eng.set_cdp_context_override(Some(drifted));
        let DaemonResponse::Error(err) = eng.handle(DaemonRequest::ChannelOp(
            ChannelOpRequest::new(click_req.clone()).with_consent_token(Some(expected_tok.clone())),
        )) else {
            panic!("expected ConsentRequired on same-document/missing-loader drift");
        };
        assert_eq!(err.code, ErrorCode::ConsentRequired);
    }
}

#[test]
fn daemon_ch_sys_enforces_path_and_clipboard_boundaries() {
    let base = std::env::temp_dir().join(format!("wp_daemon_sys_boundary_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let allowed = base.join("allowed");
    let outside = base.join("outside");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let ok_file = allowed.join("data.csv");
    let env_file = allowed.join(".env");
    let outside_file = outside.join("secret.txt");
    std::fs::write(&ok_file, "a,b\n1,2\n").unwrap();
    std::fs::write(&env_file, "API_KEY=secret\n").unwrap();
    std::fs::write(&outside_file, "outside\n").unwrap();

    // Default Standard profile denies file stat/tail and clipboard read.
    let st = sample_state();
    let (mut eng_def, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);
    for req in [
        ChannelRequest::Sys(SysOp::FileStat {
            path: ok_file.to_string_lossy().into_owned(),
        }),
        ChannelRequest::Sys(SysOp::ReadFileTail {
            path: ok_file.to_string_lossy().into_owned(),
            max_bytes: Some(128),
        }),
        ChannelRequest::Sys(SysOp::GetClipboardText),
    ] {
        let DaemonResponse::Error(err) =
            eng_def.handle(DaemonRequest::ChannelOp(ChannelOpRequest::new(req)))
        else {
            panic!("expected PolicyDenied under fail-closed default");
        };
        assert_eq!(err.code, ErrorCode::PolicyDenied);
    }

    // Opt-in allowed_read_roots + allow_clipboard_read permits scoped reads, still denies escapes/.env.
    let mut cfg = RuntimeConfig::default();
    cfg.profile = PolicyProfile::Standard;
    cfg.channels.sys.allowed_read_roots = vec![allowed.to_string_lossy().into_owned()];
    cfg.channels.sys.allow_clipboard_read = true;
    let frozen = Arc::new(AtomicBool::new(false));
    let tracker = Arc::new(ModifierTracker::new());
    let (_w, wake) =
        InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
    let tk = Arc::new(TakeoverController::new(
        250,
        40,
        Arc::clone(&frozen),
        tracker,
        wake,
    ));
    let worker = Box::new(MockWorker {
        state: Arc::clone(&st),
        frozen: Arc::clone(&frozen),
    });
    let mut eng_opt = DaemonEngine::with_worker(
        IdempotencyJournal::open_in_memory().unwrap(),
        cfg,
        worker,
        tk,
    );

    for ok_req in [
        ChannelRequest::Sys(SysOp::FileStat {
            path: ok_file.to_string_lossy().into_owned(),
        }),
        ChannelRequest::Sys(SysOp::ReadFileTail {
            path: ok_file.to_string_lossy().into_owned(),
            max_bytes: Some(128),
        }),
        ChannelRequest::Sys(SysOp::GetClipboardText),
    ] {
        let DaemonResponse::ChannelOp(resp) =
            eng_opt.handle(DaemonRequest::ChannelOp(ChannelOpRequest::new(ok_req)))
        else {
            panic!("expected ChannelOp success with opt-in");
        };
        assert!(resp.ok);
    }

    let traversal = allowed.join("..").join("outside").join("secret.txt");
    for denied_path in [
        outside_file.to_string_lossy().into_owned(),
        traversal.to_string_lossy().into_owned(),
        env_file.to_string_lossy().into_owned(),
    ] {
        let DaemonResponse::Error(err) = eng_opt.handle(DaemonRequest::ChannelOp(
            ChannelOpRequest::new(ChannelRequest::Sys(SysOp::ReadFileTail {
                path: denied_path.clone(),
                max_bytes: Some(64),
            })),
        )) else {
            panic!("expected PolicyDenied for '{denied_path}'");
        };
        assert_eq!(err.code, ErrorCode::PolicyDenied);
    }

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn daemon_channel_mutating_ops_consent_readonly_and_vmsandbox() {
    let st = sample_state();
    let mutating_ops = vec![
        ChannelRequest::Sys(SysOp::SetClipboardText {
            text: "sk-test1234567890abcdefghijklmnop".into(),
        }),
        ChannelRequest::Excel(ExcelOp::WriteCell {
            workbook: Some(r"C:\work\book.xlsx".into()),
            sheet: Some("Sheet1".into()),
            cell: "B2".into(),
            value: "42".into(),
        }),
        ChannelRequest::Excel(ExcelOp::WriteRange {
            workbook: Some(r"C:\work\book.xlsx".into()),
            sheet: None,
            range: "A1:B2".into(),
            values: vec![vec!["1".into(), "2".into()]],
        }),
        ChannelRequest::Cdp(CdpOp::ClickSelector {
            port: Some(9222),
            target_id: "tab1".into(),
            frame_id: None,
            selector: "#go".into(),
            input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
        }),
        ChannelRequest::Cdp(CdpOp::SetValueSelector {
            port: None,
            target_id: "tab2".into(),
            frame_id: None,
            selector: "#name".into(),
            value: "alice".into(),
            input_mode: wp_core::protocol::CdpInputMode::TrustedInput,
        }),
    ];

    let (mut eng_ro, _) = make_engine(Arc::clone(&st), PolicyProfile::Readonly);
    let (mut eng_vm, _) = make_engine(Arc::clone(&st), PolicyProfile::VmSandbox);
    let (mut eng_std, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);
    let fp_std = r#"{"tag":"button","text":"Go"}"#;
    eng_std.set_cdp_context_override(Some(wp_core::protocol::CdpPageGuard {
        origin: "http://127.0.0.1:9222".into(),
        loader_id: "nav-1".into(),
        url: "http://127.0.0.1:9222/app".into(),
        dom_fingerprint: fp_std.into(),
        frame_id: String::new(),
    }));

    for op in mutating_ops {
        let scope = match &op {
            ChannelRequest::Cdp(CdpOp::ClickSelector { .. } | CdpOp::SetValueSelector { .. }) => {
                PolicyEngine::expected_cdp_bound_consent_scope(
                    &op,
                    "http://127.0.0.1:9222",
                    "nav-1",
                    "http://127.0.0.1:9222/app",
                    fp_std,
                )
                .unwrap()
            }
            _ => PolicyEngine::expected_channel_consent_scope(&op).unwrap(),
        };

        let DaemonResponse::Error(ro_err) = eng_ro.handle(DaemonRequest::ChannelOp(
            ChannelOpRequest::new(op.clone()).with_consent_token(Some(scope.clone())),
        )) else {
            panic!("expected PolicyDenied under Readonly");
        };
        assert_eq!(ro_err.code, ErrorCode::PolicyDenied);

        let DaemonResponse::ChannelOp(vm_ok) =
            eng_vm.handle(DaemonRequest::ChannelOp(ChannelOpRequest::new(op.clone())))
        else {
            panic!("expected VmSandbox allow");
        };
        assert!(vm_ok.ok);

        let DaemonResponse::Error(no_tok) =
            eng_std.handle(DaemonRequest::ChannelOp(ChannelOpRequest::new(op.clone())))
        else {
            panic!("expected ConsentRequired without token");
        };
        assert_eq!(no_tok.code, ErrorCode::ConsentRequired);
        assert_eq!(
            no_tok.details.as_deref(),
            Some(format!("expected_consent_token={scope}").as_str())
        );
        assert!(!no_tok.message.contains("sk-test1234567890abcdefghijklmnop"));

        let DaemonResponse::Error(bad_tok) = eng_std.handle(DaemonRequest::ChannelOp(
            ChannelOpRequest::new(op.clone()).with_consent_token(Some("channel:wrong:tok".into())),
        )) else {
            panic!("expected ConsentRequired on mismatched token");
        };
        assert_eq!(bad_tok.code, ErrorCode::ConsentRequired);

        let DaemonResponse::ChannelOp(ok) = eng_std.handle(DaemonRequest::ChannelOp(
            ChannelOpRequest::new(op).with_consent_token(Some(scope)),
        )) else {
            panic!("expected ChannelOp success with exact consent token");
        };
        assert!(ok.ok);
    }
}

#[test]
fn daemon_flight_recorder_logs_channel_denials_as_f6_without_secret_leak() {
    let tmp_dir =
        std::env::temp_dir().join(format!("wp_daemon_channel_flight_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let st = sample_state();
    let mut cfg = RuntimeConfig::default();
    cfg.profile = PolicyProfile::Standard;
    cfg.flight_recorder.enabled = true;
    cfg.flight_recorder.output_dir = Some(tmp_dir.to_string_lossy().into_owned());
    let frozen = Arc::new(AtomicBool::new(false));
    let tracker = Arc::new(ModifierTracker::new());
    let (_w, wake) =
        InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
    let tk = Arc::new(TakeoverController::new(
        250,
        40,
        Arc::clone(&frozen),
        tracker,
        wake,
    ));
    let worker = Box::new(MockWorker {
        state: Arc::clone(&st),
        frozen: Arc::clone(&frozen),
    });
    let mut eng = DaemonEngine::with_worker(
        IdempotencyJournal::open_in_memory().unwrap(),
        cfg,
        worker,
        tk,
    );

    let DaemonResponse::Error(e1) = eng.handle(DaemonRequest::ChannelOp(ChannelOpRequest::new(
        ChannelRequest::Sys(SysOp::FileStat {
            path: r"C:\Users\victim\.ssh\id_rsa".into(),
        }),
    ))) else {
        panic!("expected PolicyDenied");
    };
    assert_eq!(e1.code, ErrorCode::PolicyDenied);

    let secret = "sk-test1234567890abcdefghijklmnop";
    let DaemonResponse::Error(e2) = eng.handle(DaemonRequest::ChannelOp(ChannelOpRequest::new(
        ChannelRequest::Sys(SysOp::SetClipboardText {
            text: secret.into(),
        }),
    ))) else {
        panic!("expected ConsentRequired");
    };
    assert_eq!(e2.code, ErrorCode::ConsentRequired);

    let DaemonResponse::FlightRecord(fr) = eng.handle(DaemonRequest::FlightRecord {
        action: FlightRecordAction::Status,
        out_path: None,
    }) else {
        panic!("expected FlightRecord status");
    };
    assert_eq!(fr.events_count, 2);
    assert_eq!(fr.taxonomy_counts.get("f6_agent_reasoning"), Some(&2));

    let export_zip = tmp_dir.join("manual_export.zip");
    let DaemonResponse::FlightRecord(exp) = eng.handle(DaemonRequest::FlightRecord {
        action: FlightRecordAction::Export,
        out_path: Some(export_zip.to_string_lossy().into_owned()),
    }) else {
        panic!("expected FlightRecord export");
    };
    assert!(exp.bytes_written > 0);
    let zip_bytes = std::fs::read(&export_zip).unwrap();
    let zip_text = String::from_utf8_lossy(&zip_bytes);
    assert!(!zip_text.contains(secret));
    assert!(zip_text.contains("f6_agent_reasoning"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn daemon_inspect_visual_propagates_policy_and_privacy_errors_on_uncached_hwnd() {
    let st = sample_state();
    {
        let mut g = st.lock().unwrap();
        g.windows.push(WindowSummary {
            hwnd: 0x300,
            pid: 30,
            process_name: "notepad.exe".into(),
            title: "Registry Editor".into(),
            class_name: "Win".into(),
            dpi: 96,
            awareness: "PM_AWARE".into(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 600,
                bottom: 400,
            },
            is_foreground: false,
        });
        g.windows.push(WindowSummary {
            hwnd: 0x400,
            pid: 40,
            process_name: "".into(),
            title: "KeePass".into(),
            class_name: "Win".into(),
            dpi: 96,
            awareness: "PM_AWARE".into(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 600,
                bottom: 400,
            },
            is_foreground: false,
        });
    }
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    // Uncached hwnd with benign process_name but Tier-3 title must fail closed with PolicyDenied.
    let DaemonResponse::Error(pol_err) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x300),
            stage: VisualStage::V2Som,
            roi: None,
            caller_supports_vision: true,
            max_bytes: None,
        }))
    else {
        panic!("expected PolicyDenied for uncached Registry Editor title");
    };
    assert_eq!(pol_err.code, ErrorCode::PolicyDenied);
    assert_eq!(st.lock().unwrap().capture_calls.load(Ordering::SeqCst), 0);

    // Uncached hwnd with empty process_name but privacy-app title must fail closed with PrivacyAppBlocked.
    let DaemonResponse::Error(priv_err) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x400),
            stage: VisualStage::V1Ocr,
            roi: None,
            caller_supports_vision: false,
            max_bytes: None,
        }))
    else {
        panic!("expected PrivacyAppBlocked for uncached KeePass title");
    };
    assert_eq!(priv_err.code, ErrorCode::PrivacyAppBlocked);
    assert_eq!(st.lock().unwrap().capture_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn daemon_observe_foreground_and_query_zero_role_hint() {
    let st = sample_state();
    {
        let mut g = st.lock().unwrap();
        g.tree.children.retain(|n| n.role != "edit");
        g.tree
            .children
            .push(raw_node("document", "Chat input", "", vec![1, 5], false));
    }
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    let DaemonResponse::Observe(obs) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Foreground,
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    }) else {
        panic!("expected Observe for foreground window");
    };
    assert_eq!(obs.window.hwnd, 0x100);
    assert!(obs.window.is_foreground);

    // Unmatched role="Edit" emits a compact hint naming available roles.
    let DaemonResponse::Query(q) = eng.handle(DaemonRequest::Query {
        snapshot_id: Some(obs.snapshot_id.clone()),
        filter: wp_core::protocol::QueryFilter {
            role: Some("Edit".into()),
            ..Default::default()
        },
    }) else {
        panic!("expected Query receipt");
    };
    assert_eq!(q.total_matches, 0);
    assert!(q.compact_text.contains("no exact role='Edit' match"));
    assert!(q.compact_text.contains("document:1"));
    assert!(q.compact_text.contains("name_contains"));
}

#[test]
fn daemon_window_action_consent_hotkey_and_freeze_latency_stays_fresh() {
    use wp_core::protocol::{WindowActionKind, WindowActionRequest};

    let st = sample_state();
    {
        let mut g = st.lock().unwrap();
        g.tree
            .children
            .push(raw_node("listitem", "report.txt", "", vec![1, 9], false));
    }
    let (mut eng, tk) = make_engine(Arc::clone(&st), PolicyProfile::Standard);

    // 1. Trigger takeover, wait 40ms, then reject pre-flight act/batch/wait_for/window_action.
    assert!(tk.handle_raw_key(true, 0x41, false).is_some());
    let initial_lat = tk.last_freeze_latency_ms().unwrap();
    assert!(initial_lat < 20.0);
    std::thread::sleep(Duration::from_millis(40));

    let DaemonResponse::Error(act_err) = eng.handle(DaemonRequest::Act(ActRequest {
        ref_id: "e1".into(),
        action: ActionKind::Click,
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    })) else {
        panic!("expected UserTakeoverActive on act");
    };
    assert_eq!(act_err.code, ErrorCode::UserTakeoverActive);

    let DaemonResponse::Batch(b_resp) = eng.handle(DaemonRequest::Batch(BatchRequest {
        steps: vec![BatchStep::Act(ActRequest {
            ref_id: "e1".into(),
            action: ActionKind::Click,
            idempotency_key: None,
            allow_pointer_fallback: false,
            expect: None,
            settle_ms: None,
            consent_token: None,
            force_pointer: false,
        })],
        stop_on_error: true,
        idempotency_key: None,
        max_steps: None,
        skip_delta: false,
    })) else {
        panic!("expected Batch receipt while frozen");
    };
    assert_eq!(b_resp.freeze_latency_ms, Some(initial_lat));

    let DaemonResponse::WaitFor(wf_resp) = eng.handle(DaemonRequest::WaitFor(WaitForRequest {
        target: Some(WindowTarget::Hwnd(0x100)),
        condition: WaitCondition::UiIdle { quiet_ms: 50 },
        timeout_ms: Some(100),
    })) else {
        panic!("expected WaitFor receipt while frozen");
    };
    assert_eq!(wf_resp.freeze_latency_ms, Some(initial_lat));

    let DaemonResponse::Error(win_err) =
        eng.handle(DaemonRequest::WindowAction(WindowActionRequest {
            target: Some(WindowTarget::Hwnd(0x100)),
            ref_id: None,
            action: WindowActionKind::Close,
            idempotency_key: None,
            consent_token: None,
            settle_ms: None,
            wait_closed_ms: None,
        }))
    else {
        panic!("expected UserTakeoverActive on window_action");
    };
    assert_eq!(win_err.code, ErrorCode::UserTakeoverActive);
    assert_eq!(tk.last_freeze_latency_ms(), Some(initial_lat));

    // 2. Resume, verify window_close consent gating and execution.
    let _ = eng.handle(DaemonRequest::SessionControl {
        action: SessionAction::Resume,
    });
    let DaemonResponse::Act(need_tok) =
        eng.handle(DaemonRequest::WindowAction(WindowActionRequest {
            target: Some(WindowTarget::Hwnd(0x100)),
            ref_id: None,
            action: WindowActionKind::Close,
            idempotency_key: None,
            consent_token: None,
            settle_ms: None,
            wait_closed_ms: None,
        }))
    else {
        panic!("expected ConsentRequired ActionReceipt");
    };
    assert_eq!(need_tok.status, ActionStatus::Refused);
    assert_eq!(
        need_tok.error.as_ref().unwrap().code,
        ErrorCode::ConsentRequired
    );
    assert_eq!(
        need_tok.error.as_ref().unwrap().details.as_deref(),
        Some("expected_consent_token=window:0x100:close")
    );

    let DaemonResponse::Act(ok_close) =
        eng.handle(DaemonRequest::WindowAction(WindowActionRequest {
            target: Some(WindowTarget::Hwnd(0x100)),
            ref_id: None,
            action: WindowActionKind::Close,
            idempotency_key: Some("wc-1".into()),
            consent_token: Some("window:0x100:close".into()),
            settle_ms: None,
            wait_closed_ms: None,
        }))
    else {
        panic!("expected Verified window_close receipt");
    };
    assert_eq!(ok_close.status, ActionStatus::Verified);
    assert_eq!(ok_close.channel, "win32_wm_close");

    // 3. Hotkey safety on observed listitem: shift+delete requires :hotkey:shift+delete, kill-switch denied.
    let DaemonResponse::Observe(obs) = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    }) else {
        panic!("expected Observe");
    };
    let DaemonResponse::Query(q_li) = eng.handle(DaemonRequest::Query {
        snapshot_id: Some(obs.snapshot_id.clone()),
        filter: QueryFilter {
            name_contains: Some("report.txt".into()),
            ..Default::default()
        },
    }) else {
        panic!("expected Query");
    };
    let li_ref = q_li.ref_ids[0].clone();

    let DaemonResponse::Act(hk_need) = eng.handle(DaemonRequest::Act(ActRequest {
        ref_id: li_ref.clone(),
        action: ActionKind::Hotkey {
            hotkey: "Shift+Del".into(),
        },
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    })) else {
        panic!("expected Act receipt for hotkey");
    };
    assert_eq!(
        hk_need.error.as_ref().unwrap().code,
        ErrorCode::ConsentRequired
    );
    assert_eq!(
        hk_need.error.as_ref().unwrap().details.as_deref(),
        Some(
            format!(
                "expected_consent_token={}:{li_ref}:hotkey:shift+delete",
                obs.snapshot_id
            )
            .as_str()
        )
    );

    let DaemonResponse::Act(hk_blk) = eng.handle(DaemonRequest::Act(ActRequest {
        ref_id: li_ref,
        action: ActionKind::Hotkey {
            hotkey: "ctrl+alt+pause".into(),
        },
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    })) else {
        panic!("expected Act receipt for kill-switch hotkey");
    };
    assert_eq!(hk_blk.error.as_ref().unwrap().code, ErrorCode::PolicyDenied);
}

#[test]
fn daemon_visual_relative_point_preserves_password_guard_and_tile_dhash() {
    let st = sample_state();
    let pw_rect = Rect {
        left: 100,
        top: 100,
        right: 220,
        bottom: 140,
    };
    let mut tile_hashes = vec![0u64; 256];
    let expected_tx = ((0.8f32 * 15.0).round() as usize).min(15);
    let expected_ty = ((0.75f32 * 15.0).round() as usize).min(15);
    let target_hash = 0xCAFE_BABE_1234_5678u64;
    tile_hashes[expected_ty * 16 + expected_tx] = target_hash;
    {
        let mut guard = st.lock().unwrap();
        guard.visual_password_rects_override = Some(vec![pw_rect]);
        guard.visual_tile_dhashes_override = Some(tile_hashes);
    }

    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);
    let DaemonResponse::InspectVisual(vis) =
        eng.handle(DaemonRequest::InspectVisual(InspectVisualRequest {
            target: WindowTarget::Hwnd(0x100),
            stage: VisualStage::V2Som,
            roi: None,
            caller_supports_vision: true,
            max_bytes: None,
        }))
    else {
        panic!("expected InspectVisual");
    };

    // Clicking inside the redacted password box must fail closed with PrivacyAppBlocked.
    let DaemonResponse::Error(pw_err) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: vis.capture_id.clone(),
        mark_id: None,
        rel_point: Some(wp_core::protocol::RelativePoint {
            x_norm: 0.2,
            y_norm: 0.2,
            patch_px: Some(32),
        }),
        action: ActionKind::Click,
        idempotency_key: None,
        expect: None,
        settle_ms: None,
        consent_token: None,
    })) else {
        panic!("expected PrivacyAppBlocked for relative click over password rect");
    };
    assert_eq!(pw_err.code, ErrorCode::PrivacyAppBlocked);

    // Clicking a safe region forwards the exact 16x16 tile rect and tile dHash to the worker.
    let DaemonResponse::Act(ok_rcpt) = eng.handle(DaemonRequest::VisualAct(VisualActRequest {
        capture_id: vis.capture_id,
        mark_id: None,
        rel_point: Some(wp_core::protocol::RelativePoint {
            x_norm: 0.8,
            y_norm: 0.75,
            patch_px: Some(24),
        }),
        action: ActionKind::Click,
        idempotency_key: None,
        expect: None,
        settle_ms: None,
        consent_token: None,
    })) else {
        panic!("expected Act receipt for safe relative click");
    };
    assert_eq!(ok_rcpt.status, ActionStatus::Verified);

    let last = st.lock().unwrap().last_visual_action_req.clone().unwrap();
    let expected_tile = wp_core::visual::tile_rect_for_index(
        Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
        expected_tx,
        expected_ty,
    );
    assert_eq!(last.dhash_rect, Some(expected_tile));
    assert_eq!(last.expected_dhash, target_hash);
}

#[test]
fn daemon_status_snapshot_reports_active_session_rules() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);
    assert_eq!(eng.status_snapshot().active_session_rules, 0);

    let hash = "a".repeat(64);
    let prefix = format!("channel:excel:write_cell:wb={hash}:");
    eng.consent_broker
        .grant_session_rule(&prefix, now_ms(), 60_000, None)
        .unwrap();
    assert_eq!(eng.status_snapshot().active_session_rules, 1);

    eng.consent_broker.revoke_all_rules();
    assert_eq!(eng.status_snapshot().active_session_rules, 0);
}

#[test]
fn daemon_deferred_native_consent_approves_and_denies_cleanly() {
    let st = sample_state();
    let (mut eng, _) = make_engine(Arc::clone(&st), PolicyProfile::Standard);
    eng.config.safety.consent_mode = wp_core::consent::ConsentMode::NativePopup;

    let clip_req = DaemonRequest::ChannelOp(ChannelOpRequest::new(ChannelRequest::Sys(
        SysOp::SetClipboardText {
            text: "approved-text".into(),
        },
    )));
    // First pass defers the Win32 popup instead of blocking inside DaemonEngine.
    let _ = eng.handle_with_consent_defer(clip_req.clone());
    let pending = eng
        .take_pending_native_consent()
        .expect("expected deferred native consent for mutating channel_op");
    assert!(pending
        .expected_scope
        .starts_with("channel:sys:set_clipboard_text:"));

    // Denied outcome preserves DaemonResponse::Error(ConsentRequired).
    eng.set_native_consent_denied(
        pending.expected_scope.clone(),
        WpError::new(ErrorCode::ConsentRequired, "denied"),
    );
    let DaemonResponse::Error(den_err) = eng.handle(clip_req.clone()) else {
        panic!("expected Error(ConsentRequired) on denied channel_op");
    };
    assert_eq!(den_err.code, ErrorCode::ConsentRequired);

    // Approved once mints & consumes a CSPRNG nonce and executes on retry.
    eng.grant_native_consent_once(&pending.expected_scope, [7u8; 32]);
    let DaemonResponse::ChannelOp(ok_ch) = eng.handle(clip_req) else {
        panic!("expected ChannelOp success after native approval");
    };
    assert!(ok_ch.ok);

    // Destructive UI act also defers and wraps denied outcome as ActionStatus::Refused.
    let _ = eng.handle(DaemonRequest::Observe {
        target: WindowTarget::Hwnd(0x100),
        max_bytes: None,
        max_nodes: None,
        mode: ObserveMode::Full,
    });
    let DaemonResponse::Query(q_del) = eng.handle(DaemonRequest::Query {
        snapshot_id: None,
        filter: QueryFilter {
            automation_id: Some("btnDel".into()),
            ..Default::default()
        },
    }) else {
        panic!("expected Query response for btnDel");
    };
    let del_ref = q_del.ref_ids[0].clone();
    let act_req = DaemonRequest::Act(ActRequest {
        ref_id: del_ref,
        action: ActionKind::Click,
        idempotency_key: None,
        allow_pointer_fallback: false,
        expect: None,
        settle_ms: None,
        consent_token: None,
        force_pointer: false,
    });
    let _ = eng.handle_with_consent_defer(act_req.clone());
    let act_pending = eng
        .take_pending_native_consent()
        .expect("expected deferred native consent for destructive act");
    eng.set_native_consent_denied(
        act_pending.expected_scope,
        WpError::new(ErrorCode::ConsentRequired, "denied"),
    );
    let DaemonResponse::Act(refused) = eng.handle(act_req) else {
        panic!("expected Act(Refused) on denied destructive UI act");
    };
    assert_eq!(refused.status, ActionStatus::Refused);
    assert_eq!(
        refused.error.as_ref().map(|e| e.code),
        Some(ErrorCode::ConsentRequired)
    );
}

#[test]
fn daemon_right_middle_click_and_scroll_bounds() {
    let st = sample_state();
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
        panic!("expected Query response for btnSave");
    };
    let save_ref = q_save.ref_ids[0].clone();

    for bad_scroll in [
        ActionKind::Scroll { dx: 0, dy: 0 },
        ActionKind::Scroll { dx: 0, dy: 2401 },
        ActionKind::Scroll { dx: -2401, dy: 0 },
    ] {
        let DaemonResponse::Act(refused) = eng.handle(DaemonRequest::Act(ActRequest {
            ref_id: save_ref.clone(),
            action: bad_scroll,
            idempotency_key: None,
            allow_pointer_fallback: true,
            expect: None,
            settle_ms: None,
            consent_token: None,
            force_pointer: false,
        })) else {
            panic!("expected Act refusal for invalid scroll");
        };
        assert_eq!(refused.status, ActionStatus::Refused);
        assert_eq!(
            refused.error.as_ref().map(|e| e.code),
            Some(ErrorCode::InvalidRequest)
        );
    }

    for ok_action in [
        ActionKind::RightClick,
        ActionKind::MiddleClick,
        ActionKind::Scroll { dx: 0, dy: -120 },
    ] {
        let DaemonResponse::Act(ok) = eng.handle(DaemonRequest::Act(ActRequest {
            ref_id: save_ref.clone(),
            action: ok_action,
            idempotency_key: None,
            allow_pointer_fallback: true,
            expect: None,
            settle_ms: None,
            consent_token: None,
            force_pointer: false,
        })) else {
            panic!("expected Act success for valid pointer verb");
        };
        assert_eq!(ok.status, ActionStatus::Verified);
    }
}
