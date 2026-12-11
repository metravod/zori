use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc;
use zori::runner::acp::{
    config_option, config_option_current, AcpClient, AcpError, PermissionOptionKind,
    PermissionOutcome, SessionEvent, SessionUpdate, StopReason, ToolCallStatus,
};

fn fake_agent_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("acp")
        .join("fake_acp_agent.py")
}

fn spawn_fake(
    mode: &str,
) -> (
    AcpClient,
    zori::runner::acp::AcpEvents,
    tokio::process::Child,
) {
    let script = fake_agent_script();
    let args = vec![
        script.to_string_lossy().into_owned(),
        "--mode".to_string(),
        mode.to_string(),
    ];
    AcpClient::spawn("python3", &args, None, &[]).expect("spawn fake_acp_agent.py")
}

fn drain_available(rx: &mut mpsc::UnboundedReceiver<SessionEvent>) -> Vec<SessionEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

#[tokio::test]
async fn full_turn_with_usage_tool_call_plan_and_unknown_updates() {
    let (client, mut events, mut child) = spawn_fake("full");

    let init = client.initialize().await.expect("initialize");
    assert_eq!(init.protocol_version, 1);
    assert!(init.agent_capabilities.load_session);
    assert_eq!(
        init.agent_info.as_ref().map(|i| i.name.as_str()),
        Some("affogato")
    );

    let session = client
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");
    assert_eq!(session.session_id, "showy-redcurrant");

    let prompt_res = client
        .prompt(&session.session_id, "Read hello.txt")
        .await
        .expect("session/prompt");

    assert_eq!(prompt_res.stop_reason, StopReason::EndTurn);
    let usage = prompt_res.usage.expect("usage present");
    assert_eq!(usage.total_tokens, Some(11841));
    assert_eq!(usage.input_tokens, Some(11773));
    assert_eq!(usage.output_tokens, Some(68));
    assert_eq!(usage.cached_read_tokens, Some(11584));

    let received = drain_available(&mut events.updates);

    // Service + unknown updates landed in Other without crashing.
    let other_kinds: Vec<&str> = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::Other { kind, .. } => Some(kind.as_str()),
            _ => None,
        })
        .collect();
    assert!(other_kinds.contains(&"config_option_update"));
    assert!(other_kinds.contains(&"current_mode_update"));
    assert!(other_kinds.contains(&"available_commands_update"));
    assert!(other_kinds.contains(&"session_info_update"));
    assert!(other_kinds.contains(&"future_unknown_kind"));

    // Thought chunk parsed.
    let thoughts: Vec<&str> = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentThoughtChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(thoughts.len(), 1);
    assert!(thoughts[0].contains("banana-42"));

    // Plan parsed.
    let plans: Vec<_> = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::Plan(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].entries.len(), 2);
    assert_eq!(plans[0].entries[0].content, "Read hello.txt");

    // tool_call -> tool_call_update (in_progress -> completed + terminal_exit + content).
    let tool_calls: Vec<_> = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::ToolCall(tc) => Some(tc),
            _ => None,
        })
        .collect();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(
        tool_calls[0].tool_call_id,
        "exec:0#50ee2c6db1fa4d9e907265f63d8e276f"
    );
    assert_eq!(tool_calls[0].title.as_deref(), Some("Read ./hello.txt"));
    assert_eq!(tool_calls[0].kind.as_deref(), Some("execute"));

    let tool_updates: Vec<_> = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::ToolCallUpdate(u) => Some(u),
            _ => None,
        })
        .collect();
    assert_eq!(tool_updates.len(), 2);
    assert_eq!(tool_updates[0].status, Some(ToolCallStatus::InProgress));
    assert_eq!(tool_updates[1].status, Some(ToolCallStatus::Completed));
    assert_eq!(tool_updates[1].text_output(), "ZORI-PROBE-CONTENT-7\n");
    let term_exit = tool_updates[1]
        .terminal_exit
        .as_ref()
        .expect("terminal_exit parsed from _meta");
    assert_eq!(term_exit.exit_code, Some(0));
    assert_eq!(term_exit.terminal_id.as_deref(), Some("169229"));
    assert_eq!(term_exit.signal, None);

    // Streamed agent message chunks reassemble cleanly.
    let message: String = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentMessageChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(message, "ZORI-PROBE-CONTENT-7");

    // usage_update parsed.
    let usage_updates: Vec<_> = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::UsageUpdate(u) => Some(u),
            _ => None,
        })
        .collect();
    assert_eq!(usage_updates.len(), 1);
    assert_eq!(usage_updates[0].used, Some(12600));
    assert_eq!(usage_updates[0].size, Some(262144));

    client.close();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("child exits promptly")
        .expect("wait child");
    assert!(status.success());
}

#[tokio::test]
async fn request_permission_with_reject_callback() {
    let (client, events, mut child) = spawn_fake("permission_reject");

    // Exercise callback-based permission handling (picks reject_once).
    let mut updates = events.with_permission_callback(|req| async move {
        assert_eq!(req.session_id, "showy-redcurrant");
        assert_eq!(
            req.tool_call.tool_call_id,
            "exec:0#9188c29388b14c618bfcfc938298c76c"
        );
        let reject = req
            .options
            .iter()
            .find(|o| o.kind == PermissionOptionKind::RejectOnce)
            .expect("reject_once option present");
        PermissionOutcome::Selected {
            option_id: reject.option_id.clone(),
        }
    });

    client.initialize().await.expect("initialize");
    let session = client
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");
    let res = client
        .prompt(&session.session_id, "Create created.txt")
        .await
        .expect("session/prompt");

    assert_eq!(res.stop_reason, StopReason::EndTurn);
    let usage = res.usage.expect("usage");
    assert_eq!(usage.total_tokens, Some(12201));
    assert_eq!(usage.cached_read_tokens, Some(11840));

    let received = drain_available(&mut updates);
    let message: String = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentMessageChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(message, "permission:reject_once");

    client.close();
    let _ = child.wait().await;
}

#[tokio::test]
async fn request_permission_via_channel_and_drop_cancels() {
    // 1. Explicit channel select("reject_once").
    let (client, mut events, mut child) = spawn_fake("permission_reject");
    client.initialize().await.expect("initialize");
    let session = client
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");

    let perm_task = tokio::spawn(async move {
        let perm = events
            .permissions
            .recv()
            .await
            .expect("incoming permission");
        assert!(perm
            .request
            .options
            .iter()
            .any(|o| o.kind == PermissionOptionKind::AllowOnce));
        assert!(perm
            .request
            .options
            .iter()
            .any(|o| o.kind == PermissionOptionKind::AllowAlways));
        perm.select("reject_once").expect("send reject_once");
        events.updates
    });

    let res = client
        .prompt(&session.session_id, "Create file")
        .await
        .expect("prompt");
    assert_eq!(res.stop_reason, StopReason::EndTurn);

    let mut updates = perm_task.await.expect("perm task");
    let text: String = drain_available(&mut updates)
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentMessageChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(text, "permission:reject_once");
    client.close();
    let _ = child.wait().await;

    // 2. Dropping IncomingPermission sends cancelled automatically (never hangs).
    let (client2, mut events2, mut child2) = spawn_fake("permission_reject");
    client2.initialize().await.expect("initialize");
    let session2 = client2
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");

    let drop_task = tokio::spawn(async move {
        let perm = events2
            .permissions
            .recv()
            .await
            .expect("incoming permission");
        drop(perm);
        events2.updates
    });

    let res2 = client2
        .prompt(&session2.session_id, "Create file")
        .await
        .expect("prompt");
    assert_eq!(res2.stop_reason, StopReason::EndTurn);
    let mut updates2 = drop_task.await.expect("drop task");
    let text2: String = drain_available(&mut updates2)
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentMessageChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(text2, "permission:cancelled");
    client2.close();
    let _ = child2.wait().await;
}

#[tokio::test]
async fn cancel_mid_turn_returns_stop_reason_cancelled() {
    let (client, mut events, mut child) = spawn_fake("cancel");

    client.initialize().await.expect("initialize");
    let session = client
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");
    let sid = session.session_id.clone();

    let cancel_handle = client.cancel_handle();
    let cancel_sid = sid.clone();

    // Wait for first agent_message_chunk, then issue session/cancel concurrently with prompt().
    let cancel_task = tokio::spawn(async move {
        while let Some(ev) = events.updates.recv().await {
            if matches!(ev.update, SessionUpdate::AgentMessageChunk { .. }) {
                cancel_handle
                    .cancel(&cancel_sid)
                    .expect("send session/cancel");
                break;
            }
        }
    });

    let res = tokio::time::timeout(Duration::from_secs(5), client.prompt(&sid, "Count forever"))
        .await
        .expect("prompt resolves after cancel")
        .expect("prompt ok");

    cancel_task.await.expect("cancel task");
    assert_eq!(res.stop_reason, StopReason::Cancelled);
    assert!(res.usage.is_none());

    client.close();
    let _ = child.wait().await;
}

#[tokio::test]
async fn load_session_replays_history_and_continues_turn() {
    let (client, mut events, mut child) = spawn_fake("load");

    client.initialize().await.expect("initialize");
    let loaded = client
        .load_session("showy-redcurrant", Path::new("/tmp"))
        .await
        .expect("session/load");
    assert_eq!(
        loaded
            .modes
            .as_ref()
            .and_then(|m| m.current_mode_id.as_deref()),
        Some("accept-edits")
    );

    // History notifications are already queued before load_session returns.
    let replay = drain_available(&mut events.updates);
    assert!(replay.iter().any(|e| matches!(
        &e.update,
        SessionUpdate::UserMessageChunk { content, .. }
            if content.text() == Some("Remember codeword banana-42")
    )));
    assert!(replay
        .iter()
        .any(|e| matches!(&e.update, SessionUpdate::AgentThoughtChunk { .. })));
    assert!(replay.iter().any(|e| matches!(
        &e.update,
        SessionUpdate::AgentMessageChunk { content, .. } if content.text() == Some("ok")
    )));
    assert!(replay
        .iter()
        .any(|e| matches!(&e.update, SessionUpdate::ToolCall(_))));
    assert!(replay
        .iter()
        .any(|e| matches!(&e.update, SessionUpdate::ToolCallUpdate(_))));

    // Follow-up prompt on the loaded session.
    let res = client
        .prompt("showy-redcurrant", "What was the codeword?")
        .await
        .expect("prompt after load");
    assert_eq!(res.stop_reason, StopReason::EndTurn);
    let usage = res.usage.expect("usage");
    assert_eq!(usage.total_tokens, Some(11581));
    assert_eq!(usage.cached_read_tokens, None);

    let turn_updates = drain_available(&mut events.updates);
    let reply: String = turn_updates
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentMessageChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(reply, "banana-42");

    client.close();
    let _ = child.wait().await;
}

#[tokio::test]
async fn opencode_config_options_select_model_effort_and_mode_before_prompt() {
    let (client, mut events, mut child) = spawn_fake("opencode");
    client.initialize().await.expect("initialize");
    let session = client
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");
    assert!(
        session.modes.is_none(),
        "OpenCode exposes mode as config, not session modes"
    );
    let mut options = session.config_options;
    assert_eq!(
        config_option_current(config_option(&options, "model").expect("model option")),
        Some("opencode/big-pickle")
    );

    let refreshed = client
        .set_config_option(&session.session_id, "model", "zai-coding-plan/glm-5.4")
        .await
        .expect("set model")
        .expect("OpenCode returns refreshed configOptions");
    options = refreshed;
    assert_eq!(
        config_option_current(config_option(&options, "model").expect("model option")),
        Some("zai-coding-plan/glm-5.4")
    );
    assert!(config_option(&options, "effort").is_some());

    let refreshed = client
        .set_config_option(&session.session_id, "effort", "high")
        .await
        .expect("set effort")
        .expect("refreshed options");
    options = refreshed;
    assert_eq!(
        config_option_current(config_option(&options, "effort").expect("effort option")),
        Some("high")
    );
    let refreshed = client
        .set_config_option(&session.session_id, "mode", "plan")
        .await
        .expect("set mode")
        .expect("refreshed options");
    options = refreshed;
    assert_eq!(
        config_option_current(config_option(&options, "mode").expect("mode option")),
        Some("plan")
    );

    let res = client
        .prompt(&session.session_id, "first turn")
        .await
        .expect("prompt");
    assert_eq!(res.stop_reason, StopReason::EndTurn);
    let usage = res.usage.expect("usage");
    assert_eq!(usage.thought_tokens, Some(2));
    assert_eq!(usage.cached_read_tokens, Some(3));
    assert_eq!(usage.cached_write_tokens, Some(1));

    let received = drain_available(&mut events.updates);
    let message: String = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentMessageChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(
        message,
        "OC model=zai-coding-plan/glm-5.4 effort=high mode=plan dash=no prompt=1"
    );
    assert!(received.iter().any(|e| matches!(
        &e.update,
        SessionUpdate::Other { kind, .. } if kind == "opencode_future_unknown"
    )));

    client.close();
    let _ = child.wait().await;
}

#[tokio::test]
async fn eof_without_prompt_response_returns_unexpected_eof_error() {
    let (client, mut events, mut child) = spawn_fake("eof_on_prompt");

    client.initialize().await.expect("initialize");
    let session = client
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");

    let err = client
        .prompt(&session.session_id, "Crash mid-turn")
        .await
        .expect_err("expected UnexpectedEof");

    match err {
        AcpError::UnexpectedEof { method } => assert_eq!(method, "session/prompt"),
        other => panic!("expected AcpError::UnexpectedEof, got {other:?}"),
    }

    // Partial update before crash was still delivered.
    let received = drain_available(&mut events.updates);
    assert!(received.iter().any(|e| matches!(
        &e.update,
        SessionUpdate::AgentMessageChunk { content, .. }
            if content.text() == Some("partial before crash")
    )));

    let _ = child.wait().await;
}

#[tokio::test]
async fn unexpected_fs_request_from_agent_receives_method_not_found() {
    let (client, mut events, mut child) = spawn_fake("fs_disabled");

    client.initialize().await.expect("initialize");
    let session = client
        .new_session(Path::new("/tmp"))
        .await
        .expect("session/new");
    let res = client
        .prompt(&session.session_id, "Try fs")
        .await
        .expect("prompt completes");
    assert_eq!(res.stop_reason, StopReason::EndTurn);

    let received = drain_available(&mut events.updates);
    let text: String = received
        .iter()
        .filter_map(|e| match &e.update {
            SessionUpdate::AgentMessageChunk { content, .. } => content.text(),
            _ => None,
        })
        .collect();
    assert_eq!(text, "fs_error_code:-32601");

    client.close();
    let _ = child.wait().await;
}

/// Live smoke test against real `devin acp` (`swe-2-1-medium`) via `TrackedRun`.
/// Run manually with: `cargo test --test acp live_devin_acp_two_turn_probe -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_devin_acp_two_turn_probe() {
    use zori::artifacts;
    use zori::config::Flow;
    use zori::runner::{self, TrackedRun};
    use zori::state::{Emitter, RunState, SessionRef, TaskStatus};

    let dir = std::env::temp_dir().join(artifacts::new_run_id("live-devin-acp"));
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("hello.txt"), "ZORI-LIVE-ACP-99\n").unwrap();

    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: live-devin-acp
workspace: "{}"
watchdog:
  unattended: true
tasks:
  - id: probe
    harness: devin
    model: swe-2-1-medium
    in: "Read ./hello.txt, remember the codeword 'mango-73', and reply with ONLY the exact text from hello.txt."
"#,
        ws.display()
    ))
    .unwrap();

    let plan = runner::plan(&flow).unwrap();
    let run_dir = dir.join("run");
    let sessions_dir = dir.join("sessions");
    let metas: Vec<_> = flow
        .tasks
        .iter()
        .map(|t| {
            (
                t.id.clone(),
                t.harness.clone(),
                t.model.clone(),
                t.optional,
                t.depends_on.clone(),
            )
        })
        .collect();
    let state = RunState::new(
        "live-devin-acp".into(),
        flow.name.clone(),
        dir.join("flow.yml"),
        Some(run_dir.clone()),
        plan.levels.clone(),
        &metas,
    );
    let em = Emitter::new(state);
    let tr = TrackedRun::new(flow, plan, &[], run_dir, sessions_dir).unwrap();

    // Turn 1: fresh ACP session (session/new) + tool call + usage + sessionId.
    tr.run_all(&em).await;
    let snap1 = em.snapshot();
    let n1 = &snap1.nodes["probe"];
    println!(
        "=== TURN 1 ===\n{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "status": n1.status,
            "session": n1.session,
            "output": n1.output,
            "turns": n1.turns,
            "thoughts": n1.thoughts,
            "tool_calls": n1.tool_calls,
            "progress": n1.progress,
            "metrics": n1.metrics,
        }))
        .unwrap()
    );
    assert_eq!(n1.status, TaskStatus::Done);
    let sid1 = match &n1.session {
        Some(SessionRef::Acp { harness, id }) if harness == "devin" && !id.is_empty() => id.clone(),
        other => panic!("expected canonical ACP session, got {other:?}"),
    };
    let m1 = n1.metrics.as_ref().expect("metrics after turn 1");
    assert_eq!(m1.usage_source, "acp");
    assert!(m1
        .tokens
        .as_ref()
        .is_some_and(|t| t.input > 0 && t.output > 0));

    // Turn 2: steer in a new `devin acp` process via `session/load`.
    tr.steer(
        &em,
        "probe",
        "What codeword did I ask you to remember? Reply with ONLY the codeword.",
        None,
    )
    .await
    .unwrap();
    let snap2 = em.snapshot();
    let n2 = &snap2.nodes["probe"];
    println!(
        "=== TURN 2 (STEER / session/load) ===\n{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "status": n2.status,
            "session": n2.session,
            "output": n2.output,
            "turns": n2.turns,
            "thoughts_count": n2.thoughts.len(),
            "tool_calls_count": n2.tool_calls.len(),
            "metrics": n2.metrics,
        }))
        .unwrap()
    );
    assert_eq!(n2.status, TaskStatus::Done);
    assert!(
        n2.output.to_lowercase().contains("mango-73"),
        "expected resumed session to remember mango-73, got: {:?}",
        n2.output
    );
    assert!(
        matches!(&n2.session, Some(SessionRef::Acp { harness, id }) if harness == "devin" && id == &sid1)
    );
    let _ = std::fs::remove_dir_all(dir);
}
