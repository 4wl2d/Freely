//! Process tests use temporary, deterministic scripts, never an installed CLI.

use freely_llm::*;
use std::collections::HashMap;
use std::path::PathBuf;

#[cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, sync::Arc, time::Duration};
#[cfg(unix)]
use tempfile::TempDir;

#[test]
fn malformed_grok_result_cannot_be_finished_as_success() {
    let mut parser = GrokBuildStreamParser::default();
    parser
        .consume(br#"{"type":"system","subtype":"init","tools":[],"mcp_servers":[]}"#)
        .unwrap();
    let invalid = br#"{"type":"result","is_error":false,"result":"answer","usage":{"input_tokens":5},"stop_reason":"unknown"}"#;
    assert_eq!(
        parser.consume(invalid),
        Err(GrokBuildError::InvalidResponse)
    );
    assert_eq!(parser.finish(), Err(GrokBuildError::InvalidResponse));
}

#[test]
fn grok_build_stream_parser_enforces_empty_tools_and_strict_framing() {
    let ready = br#"{"type":"system","subtype":"init","tools":[],"mcp_servers":[]}"#;
    let delta = br#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Ready"}}}"#;
    let result = br#"{"type":"result","is_error":false,"stop_reason":"end_turn","result":"Ready","usage":{"input_tokens":80,"output_tokens":2}}"#;

    let mut parser = GrokBuildStreamParser::default();
    assert_eq!(
        parser.consume(ready).unwrap(),
        vec![LlmEvent::ProviderPrivacy {
            zero_data_retention: None
        }]
    );
    assert!(parser
        .consume(br#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"private"}}}"#)
        .unwrap()
        .is_empty());
    assert_eq!(
        parser.consume(delta).unwrap(),
        vec![LlmEvent::TextDelta("Ready".into())]
    );
    assert_eq!(parser.finish(), Err(GrokBuildError::InvalidResponse));
    assert!(parser.consume(result).unwrap().is_empty());
    assert_eq!(parser.finish().unwrap().last(), Some(&LlmEvent::Completed));

    // Rejects non-empty tools/mcp or missing inventory
    for bad in [
        r#"{"type":"system","subtype":"init","tools":["bash"],"mcp_servers":[]}"#,
        r#"{"type":"system","subtype":"init","tools":[],"mcp_servers":[{}]}"#,
        r#"{"type":"system","subtype":"init"}"#,
    ] {
        let mut p = GrokBuildStreamParser::default();
        assert_eq!(
            p.consume(bad.as_bytes()),
            Err(GrokBuildError::IncompatibleRuntime)
        );
    }
}

#[test]
fn grok_account_accepts_only_subscription_login() {
    let acc = GrokBuildAccount::parse(
        "You are logged in with grok.com.\nAvailable models:\n * grok-4.6 (default)\n - grok-4.5",
    )
    .unwrap();
    assert_eq!(acc.models, vec!["grok-4.6", "grok-4.5"]);
    assert_eq!(
        GrokBuildAccount::parse("You are logged in with an API key.\n * grok-4.6"),
        Err(GrokBuildError::SignInRequired)
    );
    for statuses in [
        "You are logged in with an API key.\nYou are logged in with grok.com.",
        "You are logged in with grok.com.\nYou are logged in with an API key.",
    ] {
        assert_eq!(
            GrokBuildAccount::parse(&format!("{statuses}\n * grok-4.6")),
            Err(GrokBuildError::SignInRequired)
        );
    }
}

#[test]
fn grok_child_receives_only_the_sanitized_environment() {
    let inherited = HashMap::from([
        ("HOME".into(), "/user".into()),
        ("PATH".into(), "/untrusted/bin".into()),
        ("XAI_API_KEY".into(), "private".into()),
        ("GROK_CONFIG".into(), "private".into()),
        ("GROK_STORAGE_MODE".into(), "writeback".into()),
    ]);
    let env = GrokBuildRuntime::sanitized_environment(
        &PathBuf::from("/tmp/home"),
        &PathBuf::from("/user/.grok/auth.json"),
        &inherited,
    );
    assert_eq!(env.get("HOME").map(String::as_str), Some("/user"));
    assert!(!env.contains_key("XAI_API_KEY"));
    assert!(!env.contains_key("GROK_CONFIG"));
    assert_eq!(
        env.get("GROK_STORAGE_MODE").map(String::as_str),
        Some("local")
    );
    assert_eq!(
        env.get("GROK_CLAUDE_HOOKS_ENABLED").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        env.get("GROK_MANAGED_MCPS_ENABLED").map(String::as_str),
        Some("0")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn grok_build_runtime_caches_models_and_cleans_workspace_and_enforces_timeout() {
    let dir = TempDir::new().unwrap();
    let count_file = dir.path().join("calls.txt");
    let script = dir.path().join("grok");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho x >> '{}'\nif [ \"$1\" = \"models\" ]; then\n  printf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n  exit 0\nfi\nif [ \"$1\" = \"sleep\" ]; then\n  exec /bin/sleep 60\nfi\nprintf 'first\\nlast'\n",
            count_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );

    // 1. Session-scoped models cache: two calls invoke subprocess only ONCE!
    let a1 = runtime.account(false).await.unwrap();
    let a2 = runtime.account(false).await.unwrap();
    assert_eq!(a1, a2);
    let calls = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(calls, 1, "models preflight must be cached per session");

    // 2. Output drain & workspace cleanup
    let mut lines = Vec::new();
    let code = runtime
        .run_process(&[], Duration::from_secs(5), |l| {
            lines.push(String::from_utf8_lossy(l).to_string());
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(lines, vec!["first", "last"]);
    assert!(fs::read_dir(&runtime.temporary_root)
        .unwrap()
        .next()
        .is_none());

    // 3. Timeout kills child and cleans workspace
    let err = runtime
        .run_process(&["sleep".into()], Duration::from_millis(120), |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err, GrokBuildError::TimedOut);
    assert!(fs::read_dir(&runtime.temporary_root)
        .unwrap()
        .next()
        .is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn grok_wait_deadline_covers_child_that_closed_stdout() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(&script, "#!/bin/sh\nexec 1>&-\nexec /bin/sleep 60\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        runtime.run_process(&[], Duration::from_millis(150), |_| Ok(())),
    )
    .await
    .expect("runtime wait must have its own deadline");
    assert_eq!(result, Err(GrokBuildError::TimedOut));
    assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn grok_retires_descendant_after_the_leader_exits_successfully() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(
        &script,
        "#!/bin/sh\n/bin/sleep 10 <../home/config.toml >/dev/null 2>&1 &\nprintf '%s\\n' \"$$\"\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );
    let mut group = None;
    let status = runtime
        .run_process(&[], Duration::from_secs(5), |line| {
            group = Some(
                std::str::from_utf8(line)
                    .unwrap()
                    .parse::<libc::pid_t>()
                    .unwrap(),
            );
            Ok(())
        })
        .await
        .unwrap();
    let group = group.unwrap();
    assert_eq!(status, 0);
    assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
    // Probe the fixture's process group without delivering a signal.
    assert_eq!(unsafe { libc::kill(-group, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn grok_discards_staged_request_when_the_cli_cannot_start() {
    for retire_launcher in ["/bin/rm -f", "/bin/chmod 600"] {
        let dir = TempDir::new().unwrap();
        let script = dir.path().join("grok");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n{retire_launcher} \"$0\" || exit 1\nprintf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n",
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = GrokBuildRuntime::new(
            script,
            dir.path().join("auth.json"),
            dir.path().join("runs"),
        );
        let result = runtime
            .generate(
                &LlmRequest::new("Synthetic instruction", "Synthetic context", 50, "session"),
                &XaiConfiguration::default(),
                |_| Ok(()),
            )
            .await;
        assert_eq!(
            result,
            Err(LlmError::GrokBuild(GrokBuildError::NotInstalled))
        );
        assert_eq!(fs::read_dir(&runtime.temporary_root).unwrap().count(), 0);
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn grok_aborted_owner_reaps_the_child_and_retains_the_unconfirmed_workspace() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(
        &script,
        "#!/bin/sh\nprintf '%s\\n' \"$$\"\nexec /bin/sleep 20\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runs = dir.path().join("runs");
    let runtime = GrokBuildRuntime::new(script, dir.path().join("auth.json"), runs.clone());
    let (started, ready) = tokio::sync::oneshot::channel();
    let request = tokio::spawn(async move {
        let mut started = Some(started);
        runtime
            .run_process(&[], Duration::from_secs(10), |line| {
                let pid = std::str::from_utf8(line)
                    .unwrap()
                    .parse::<libc::pid_t>()
                    .unwrap();
                started.take().unwrap().send(pid).unwrap();
                Ok(())
            })
            .await
    });
    let pid = tokio::time::timeout(Duration::from_secs(5), ready)
        .await
        .unwrap()
        .unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let mut status = std::mem::MaybeUninit::uninit();
            // WNOWAIT observes exit but leaves reaping to the production owner.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    status.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == -1 {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ECHILD)
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the aborted request's child was not reaped");
    assert_eq!(fs::read_dir(runs).unwrap().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn grok_cancel_all_waits_for_subprocess_and_removes_private_workspace() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("grok");
    fs::write(
        &script,
        concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = models ]; then\n",
            "  printf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n",
            "  exit 0\n",
            "fi\n",
            "trap '' TERM\n",
            "printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"tools\":[],\"mcp_servers\":[]}'\n",
            "while :; do /bin/sleep 20; done\n",
        ),
    ).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runs = dir.path().join("runs");
    let provider = GrokBuildProvider::new(
        GrokBuildRuntime::new(script, dir.path().join("auth.json"), runs.clone()),
        XaiConfiguration::default(),
        Arc::new(SharedRequestBudget::default()),
    );
    let mut stream = provider
        .stream(LlmRequest::new("Instruction", "Context", 50, "session"))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), stream.recv())
            .await
            .unwrap()
            .unwrap(),
        Ok(LlmEvent::ProviderPrivacy {
            zero_data_retention: None
        })
    );
    let run = fs::read_dir(&runs).unwrap().next().unwrap().unwrap().path();
    for (path, expected) in [(run.clone(), 0o700), (run.join("prompt.json"), 0o600)] {
        assert_eq!(
            path.metadata().unwrap().permissions().mode() & 0o777,
            expected
        );
    }

    let started_cancelling = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(provider.cancel_all(), provider.cancel_all());
    })
    .await
    .unwrap();
    assert!(started_cancelling.elapsed() >= Duration::from_secs(1));
    assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
    assert_eq!(stream.recv().await, Some(Err(LlmError::Cancelled)));
    assert!(stream.recv().await.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn grok_models_cache_is_scoped_to_session_and_failed_exit_cannot_complete() {
    let dir = TempDir::new().unwrap();
    let count = dir.path().join("model-lookups");
    let script = dir.path().join("grok");
    let fixture = format!(
        concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = models ]; then\n",
            "  printf '.\\n' >> '{}'\n",
            "  printf 'You are logged in with grok.com.\\n * grok-4.6\\n'\n",
            "  exit 0\n",
            "fi\n",
            "printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"tools\":[],\"mcp_servers\":[]}}'\n",
            "printf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"Fixture\",\"stop_reason\":\"end_turn\"}}'\n",
            "if [ -f '{}' ]; then exit 1; fi\n",
        ),
        count.display(),
        dir.path().join("bad-exit").display(),
    );
    fs::write(&script, fixture).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = GrokBuildRuntime::new(
        script,
        dir.path().join("auth.json"),
        dir.path().join("runs"),
    );
    let config = XaiConfiguration::default();
    for session in ["first", "first", "second"] {
        let mut events = Vec::new();
        runtime
            .generate(
                &LlmRequest::new("Instruction", "Context", 50, session),
                &config,
                |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_eq!(events.last(), Some(&LlmEvent::Completed));
    }
    assert_eq!(fs::read_to_string(&count).unwrap().lines().count(), 2);
    fs::write(dir.path().join("bad-exit"), []).unwrap();
    for _ in 0..2 {
        let mut events = Vec::new();
        let result = runtime
            .generate(
                &LlmRequest::new("Instruction", "Context", 50, "second"),
                &config,
                |event| {
                    events.push(event);
                    Ok(())
                },
            )
            .await;
        assert_eq!(
            result,
            Err(LlmError::GrokBuild(GrokBuildError::RequestFailed))
        );
        assert!(events.contains(&LlmEvent::TextDelta("Fixture".into())));
        assert!(!events.contains(&LlmEvent::Completed));
    }
    assert_eq!(fs::read_to_string(count).unwrap().lines().count(), 3);
    assert_eq!(fs::read_dir(runtime.temporary_root).unwrap().count(), 0);
}
