use super::*;
use maekon_core::models::candidate_decision::{DecisionOption, DecisionUsage};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

struct TestGuard {
    deny: AtomicBool,
}

impl TestGuard {
    fn allow() -> Self {
        Self {
            deny: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl CandidateAttemptGuard for TestGuard {
    async fn checkpoint(&self) -> Result<(), DecisionUnavailable> {
        if self.deny.load(Ordering::Acquire) {
            Err(DecisionUnavailable::Cancelled)
        } else {
            Ok(())
        }
    }
}

fn sample_text() -> DecisionText {
    DecisionText {
        goal: "Pick the matching unit-price cell".into(),
        candidates: vec![
            DecisionOption {
                id: "c0".into(),
                text: "Supply price 12,500".into(),
                role: Some("cell".into()),
                intent: None,
                state: None,
            },
            DecisionOption {
                id: "c1".into(),
                text: "Cancel".into(),
                role: Some("button".into()),
                intent: None,
                state: None,
            },
        ],
    }
}

/// Owned std-only fake executable compiled once per test fixture. Reads its
/// behavior mode from sibling `<exe>.mode` and logs non-probe invocations to
/// `<exe>.calls` without touching any real user CLI, credential, model, or network.
struct FakeOfficialCli {
    _dir: TempDir,
    binary: PathBuf,
    mode_file: PathBuf,
    calls_file: PathBuf,
    sha256: String,
}

impl FakeOfficialCli {
    fn compile() -> Self {
        let dir = tempfile::tempdir().expect("tempdir for fake CLI");
        let source = dir.path().join("fake_cli.rs");
        let binary = dir.path().join(if cfg!(windows) {
            "fake_cli.exe"
        } else {
            "fake_cli"
        });
        let mode_file = dir.path().join("fake_cli.mode");
        let calls_file = dir.path().join("fake_cli.calls");

        std::fs::write(
            &source,
            r##"
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;

fn sibling(name: &str) -> PathBuf {
    std::env::current_exe().unwrap().parent().unwrap().join(name)
}

fn read_mode() -> String {
    std::fs::read_to_string(sibling("fake_cli.mode"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn append_call(args: &[String]) {
    let line = format!("{}\n", args.join("\t"));
    let path = sibling("fake_cli.calls");
    let mut existing = std::fs::read(&path).unwrap_or_default();
    existing.extend_from_slice(line.as_bytes());
    std::fs::write(&path, existing).unwrap();
}

fn extract_id(line: &str) -> u64 {
    let marker = "\"id\":";
    let start = line.find(marker).map(|i| i + marker.len()).unwrap_or(0);
    line[start..]
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .unwrap_or(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = read_mode();

    if args.first().map(String::as_str) == Some("--version") {
        println!("official-fake-cli 1.0.0-verified");
        return;
    }

    if args.len() == 2 && args[0] == "auth" && args[1] == "status" {
        match mode.as_str() {
            "claude_unauth" => {
                println!(r#"{{"loggedIn":false}}"#);
            }
            "claude_exit_unauth" => {
                eprintln!("Not logged in");
                std::process::exit(1);
            }
            "claude_plain_loggedin" => {
                println!(r#"{{"loggedIn":true}}"#);
            }
            "claude_apikey" => {
                println!(r#"{{"loggedIn":true,"authMethod":"api_key","apiKeySource":"ANTHROPIC_API_KEY"}}"#);
            }
            "claude_bedrock" => {
                println!(r#"{{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","apiProvider":"bedrock"}}"#);
            }
            _ => {
                println!(r#"{{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","apiKeySource":"none","apiProvider":"firstParty"}}"#);
            }
        }
        return;
    }

    if args.first().map(String::as_str) == Some("app-server") {
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout();
        let reader = BufReader::new(stdin.lock());
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.contains("\"initialize\"") {
                let id = extract_id(&line);
                writeln!(stdout, r#"{{"id":{id},"result":{{"userAgent":"fake-codex"}}}}"#).unwrap();
                stdout.flush().unwrap();
            } else if line.contains("\"account/read\"") {
                let id = extract_id(&line);
                let payload = match mode.as_str() {
                    "codex_apikey" => r#"{"account":{"type":"apiKey"},"requiresOpenaiAuth":true}"#,
                    "codex_unauth" => r#"{"account":null,"requiresOpenaiAuth":true}"#,
                    "codex_oss_unknown" => r#"{"account":null,"requiresOpenaiAuth":false}"#,
                    "codex_bedrock" => r#"{"account":{"type":"amazonBedrock"},"requiresOpenaiAuth":true}"#,
                    _ => r#"{"account":{"type":"chatgpt"},"requiresOpenaiAuth":true}"#,
                };
                writeln!(stdout, r#"{{"id":{id},"result":{payload}}}"#).unwrap();
                stdout.flush().unwrap();
                break;
            }
        }
        return;
    }

    append_call(&args);

    match mode.as_str() {
        "no_consume_429" => {
            eprintln!("Error 429: subscription quota / usage limit reached");
            std::process::exit(1);
        }
        "no_consume_unauth" => {
            eprintln!("Not logged in. Please sign in to continue.");
            std::process::exit(1);
        }
        "runaway_stdout" => {
            let mut out = std::io::stdout();
            let chunk = vec![b'x'; 65_536];
            for _ in 0..70 {
                if out.write_all(&chunk).is_err() {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
            return;
        }
        "stall" => {
            std::thread::sleep(std::time::Duration::from_secs(10));
            return;
        }
        _ => {}
    }

    let mut prompt = String::new();
    let _ = std::io::stdin().read_to_string(&mut prompt);
    assert!(prompt.contains("<<<UNTRUSTED:"), "prompt must stay nonce-fenced");

    if args.first().map(String::as_str) == Some("exec") {
        let output_path = args
            .windows(2)
            .find(|pair| pair[0] == "--output-last-message")
            .map(|pair| pair[1].clone())
            .expect("codex --output-last-message path");
        match mode.as_str() {
            "codex_ok" => {
                std::fs::write(&output_path, br#"{"selected":"c0"}"#).unwrap();
            }
            "codex_duplicate_key" => {
                std::fs::write(&output_path, br#"{"selected":"c0","selected":"c1"}"#).unwrap();
                println!(r#"{{"selected":"c0"}}"#);
            }
            "codex_missing_file_with_valid_stdout" => {
                println!(r#"{{"selected":"c0"}}"#);
            }
            "codex_oversize_file" => {
                std::fs::write(&output_path, vec![b'a'; 4 * 1024 * 1024 + 1]).unwrap();
                println!(r#"{{"selected":"c0"}}"#);
            }
            _ => {
                std::fs::write(&output_path, br#"{"selected":"none"}"#).unwrap();
            }
        }
        return;
    }

    // Claude print mode (`-p -`)
    assert_eq!(std::env::var("CLAUDE_CODE_DISABLE_ATTACHMENTS").unwrap(), "1");
    match mode.as_str() {
        "claude_ok" => {
            println!(
                r#"{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"structured_output":{{"selected":"c0"}},"usage":{{"input_tokens":31,"output_tokens":6}},"modelUsage":{{"claude-sonnet-5":{{"inputTokens":31,"outputTokens":6}}}},"tools":[],"mcp_servers":[],"permission_denials":[]}}"#
            );
        }
        "claude_forbidden_tool" => {
            println!(
                r#"{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"structured_output":{{"selected":"c0"}},"usage":{{"input_tokens":31,"output_tokens":6}},"modelUsage":{{"claude-sonnet-5":{{}}}},"tool_uses":[{{"name":"Bash"}}]}}"#
            );
        }
        "claude_model_drift" => {
            println!(
                r#"{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"structured_output":{{"selected":"c0"}},"usage":{{"input_tokens":31,"output_tokens":6}},"modelUsage":{{"claude-haiku-fallback":{{}}}}}}"#
            );
        }
        "claude_markdown_fragment" => {
            println!(
                r#"{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"```json\n{{\"selected\":\"c0\"}}\n```","usage":{{"input_tokens":19,"output_tokens":5}},"modelUsage":{{"claude-sonnet-5":{{}}}}}}"#
            );
        }
        _ => {
            println!(
                r#"{{"type":"result","subtype":"success","is_error":false,"num_turns":1,"structured_output":{{"selected":"delegate"}},"usage":{{"input_tokens":15,"output_tokens":4}},"modelUsage":{{"claude-sonnet-5":{{}}}}}}"#
            );
        }
    }
}
"##,
        )
        .expect("write fake CLI source");

        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let status = std::process::Command::new(rustc)
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .status()
            .expect("compile fake CLI");
        assert!(status.success(), "fake CLI must compile cleanly");
        std::fs::write(&mode_file, "codex_ok").unwrap();
        let sha256 = hash_regular_executable(&binary).expect("hash fake CLI");
        Self {
            _dir: dir,
            binary,
            mode_file,
            calls_file,
            sha256,
        }
    }

    fn set_mode(&self, mode: &str) {
        std::fs::write(&self.mode_file, mode).unwrap();
    }

    fn recorded_calls(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(&self.calls_file)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect()
    }

    fn clear_calls(&self) {
        let _ = std::fs::remove_file(&self.calls_file);
    }

    fn certified_policy(&self) -> VerifiedCliReleasePolicy {
        let restrictions = CliRestrictionEvidence {
            version_reference: "official-fake-cli 1.0.0-verified".into(),
            executable_sha256: self.sha256.clone(),
            built_in_tools_disabled: true,
            mcp_disabled: true,
            plugins_disabled: true,
            hooks_disabled: true,
            managed_policy_compatible: true,
            internal_retry_disabled: true,
            model_fallback_disabled: true,
        };
        VerifiedCliReleasePolicy::with_releases(vec![
            VerifiedCliRelease {
                surface: CliCandidateSurface::CodexCli,
                executable_sha256: self.sha256.clone(),
                version_reference: "official-fake-cli 1.0.0-verified".into(),
                pinned_model: "gpt-6.2-sol".into(),
                restrictions: restrictions.clone(),
            },
            VerifiedCliRelease {
                surface: CliCandidateSurface::ClaudeCli,
                executable_sha256: self.sha256.clone(),
                version_reference: "official-fake-cli 1.0.0-verified".into(),
                pinned_model: "claude-sonnet-5".into(),
                restrictions,
            },
        ])
        .expect("valid certified test policy")
    }
}

#[test]
fn claude_auth_status_classifier_separates_subscription_apikey_and_unknown_billing() {
    for (raw, expected) in [
        (r#"{"loggedIn":false}"#, CliAccountMode::Unauthenticated),
        (
            r#"{"loggedIn":true}"#,
            CliAccountMode::AuthenticatedUnknownBilling,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro","apiKeySource":"none"}"#,
            CliAccountMode::VerifiedSubscription,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro","apiKeySource":""}"#,
            CliAccountMode::VerifiedSubscription,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro","apiKeySource":"ANTHROPIC_API_KEY"}"#,
            CliAccountMode::AuthenticatedMeteredApiKey,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"api_key","subscriptionType":"pro"}"#,
            CliAccountMode::AuthenticatedMeteredApiKey,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"claude.ai","billingMode":"metered","subscriptionType":"pro"}"#,
            CliAccountMode::AuthenticatedMeteredApiKey,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","apiProvider":"vertex"}"#,
            CliAccountMode::Unavailable,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"sso","subscriptionType":"pro"}"#,
            CliAccountMode::AuthenticatedUnknownBilling,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"free"}"#,
            CliAccountMode::AuthenticatedUnknownBilling,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro","apiProvider":"proxy"}"#,
            CliAccountMode::AuthenticatedUnknownBilling,
        ),
        ("not-json", CliAccountMode::Unknown),
    ] {
        assert_eq!(classify_claude_auth_status_json(raw), expected, "{raw}");
    }
    for phrase in ["Not logged in", "Login required", "Not authenticated"] {
        assert_eq!(
            classify_claude_auth_probe_stderr(phrase),
            CliAccountMode::Unauthenticated
        );
    }
    assert_eq!(
        classify_claude_auth_probe_stderr("internal error"),
        CliAccountMode::Unknown
    );
}

#[test]
fn release_policy_executable_hashing_and_error_mappers_enforce_every_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let empty_file = dir.path().join("empty.bin");
    std::fs::write(&empty_file, b"").unwrap();
    assert_eq!(
        hash_regular_executable_capped(&empty_file, 8),
        Err(DecisionUnavailable::Rejected)
    );
    assert_eq!(
        hash_regular_executable_capped(dir.path(), 8),
        Err(DecisionUnavailable::Rejected)
    );
    assert_eq!(
        hash_regular_executable_capped(&dir.path().join("missing.bin"), 8),
        Err(DecisionUnavailable::Transport)
    );

    let exact_file = dir.path().join("exact.bin");
    std::fs::write(&exact_file, b"12345678").unwrap();
    let expected_sha = format!("sha256:{}", digest_bytes(b"12345678"));
    assert_eq!(
        hash_regular_executable_capped(&exact_file, 8),
        Ok(expected_sha.clone())
    );
    assert_eq!(
        hash_regular_executable_capped(&exact_file, 7),
        Err(DecisionUnavailable::Rejected)
    );

    // VerifiedCliReleasePolicy validation & lookup boundaries.
    let restrictions = CliRestrictionEvidence {
        version_reference: "v1".into(),
        executable_sha256: expected_sha.clone(),
        built_in_tools_disabled: true,
        mcp_disabled: true,
        plugins_disabled: true,
        hooks_disabled: true,
        managed_policy_compatible: true,
        internal_retry_disabled: true,
        model_fallback_disabled: true,
    };
    let valid_release = VerifiedCliRelease {
        surface: CliCandidateSurface::CodexCli,
        executable_sha256: expected_sha.clone(),
        version_reference: "v1".into(),
        pinned_model: "gpt-6.2-sol".into(),
        restrictions,
    };
    let policy = VerifiedCliReleasePolicy::with_releases(vec![valid_release.clone()]).unwrap();
    assert_eq!(
        policy.lookup(CliCandidateSurface::CodexCli, &expected_sha, "v1"),
        Some(&valid_release)
    );
    for (surface, sha, ver) in [
        (CliCandidateSurface::ClaudeCli, expected_sha.as_str(), "v1"),
        (CliCandidateSurface::CodexCli, "sha256:other", "v1"),
        (CliCandidateSurface::CodexCli, expected_sha.as_str(), "v2"),
    ] {
        assert_eq!(policy.lookup(surface, sha, ver), None);
    }

    for bad in [
        VerifiedCliRelease {
            executable_sha256: "bad".into(),
            ..valid_release.clone()
        },
        VerifiedCliRelease {
            version_reference: " ".into(),
            ..valid_release.clone()
        },
        VerifiedCliRelease {
            pinned_model: " ".into(),
            ..valid_release.clone()
        },
        {
            let mut r = valid_release.clone();
            r.restrictions.executable_sha256 = format!("sha256:{}", "b".repeat(64));
            r
        },
        {
            let mut r = valid_release;
            r.restrictions.version_reference = "v2".into();
            r
        },
    ] {
        assert_eq!(
            VerifiedCliReleasePolicy::with_releases(vec![bad]).err(),
            Some(DecisionUnavailable::ApprovalMissing)
        );
    }

    // Codex probed account mode mapping and nonzero exit / transport error mapping.
    for (status, detail, expected) in [
        (
            SubprocessCliAuthStatus::Authenticated,
            Some("cli_authenticated_chatgpt"),
            CliAccountMode::VerifiedSubscription,
        ),
        (
            SubprocessCliAuthStatus::Authenticated,
            Some("cli_authenticated_apikey"),
            CliAccountMode::AuthenticatedMeteredApiKey,
        ),
        (
            SubprocessCliAuthStatus::Authenticated,
            Some("cli_authenticated"),
            CliAccountMode::AuthenticatedUnknownBilling,
        ),
        (
            SubprocessCliAuthStatus::StaleSession,
            None,
            CliAccountMode::Unauthenticated,
        ),
        (
            SubprocessCliAuthStatus::Unsupported,
            None,
            CliAccountMode::Unavailable,
        ),
        (
            SubprocessCliAuthStatus::Unknown,
            None,
            CliAccountMode::Unknown,
        ),
    ] {
        assert_eq!(classify_codex_probed_account_mode(status, detail), expected);
    }

    for (msg, expected) in [
        ("HTTP 429", DecisionUnavailable::RateLimited),
        ("usage limit hit", DecisionUnavailable::RateLimited),
        ("rate limit exceeded", DecisionUnavailable::RateLimited),
        ("DNS lookup failed", DecisionUnavailable::Transport),
        ("fatal crash", DecisionUnavailable::Rejected),
        ("Please sign in", DecisionUnavailable::Unauthorized),
    ] {
        assert_eq!(
            classify_nonzero_candidate_exit(CODEX_ONESHOT_SURFACE_ID, msg, "p"),
            expected
        );
    }
    assert_eq!(
        default_pinned_model(CliCandidateSurface::CodexCli),
        "gpt-6.2-sol"
    );
    assert_eq!(
        default_pinned_model(CliCandidateSurface::ClaudeCli),
        "claude-sonnet-5"
    );
    assert_eq!(
        executable_display_reference(Path::new("/usr/bin/codex")),
        "codex"
    );
    assert_eq!(executable_display_reference(Path::new("/")), "official-cli");

    let timeout_err = CoreError::RequestTimeout {
        code: maekon_core::error_codes::NetworkCode::Timeout,
        timeout_ms: 100,
    };
    let internal = |msg: &str| CoreError::Internal {
        code: maekon_core::error_codes::InternalCode::Generic,
        message: msg.into(),
    };
    assert_eq!(
        map_transport_core_error(&timeout_err),
        DecisionUnavailable::Timeout
    );
    assert_eq!(
        map_transport_core_error(&internal("Subprocess stdin byte limit exceeded")),
        DecisionUnavailable::InvalidInput
    );
    assert_eq!(
        map_transport_core_error(&internal("Subprocess stdout byte limit exceeded")),
        DecisionUnavailable::ResponseTooLarge
    );
    assert_eq!(
        map_transport_core_error(&internal("spawn failed")),
        DecisionUnavailable::Transport
    );
    assert_eq!(
        map_output_file_core_error(&timeout_err),
        DecisionUnavailable::Timeout
    );
    assert_eq!(
        map_output_file_core_error(&internal("Subprocess output file byte limit exceeded")),
        DecisionUnavailable::ResponseTooLarge
    );
    assert_eq!(
        map_output_file_core_error(&internal("Subprocess output file is not UTF-8")),
        DecisionUnavailable::InvalidResponse
    );
}

#[tokio::test]
async fn uncertified_release_policy_leaves_installed_cli_unsupported_with_zero_spawns() {
    let fake = FakeOfficialCli::compile();
    fake.set_mode("claude_ok");
    let transport = SubprocessCliCandidateTransport::with_executables_and_policy(
        Some(fake.binary.clone()),
        Some(fake.binary.clone()),
        VerifiedCliReleasePolicy::default(),
        Arc::new(SubprocessAdmissionGate::new(2)),
    );

    let authority = transport
        .observe_authority(CliCandidateSurface::ClaudeCli)
        .await
        .expect("probe succeeds without certifying restrictions");
    assert_eq!(authority.account_mode, CliAccountMode::VerifiedSubscription);
    assert_eq!(
        authority.validate(Instant::now(), SystemTime::now()),
        Err(DecisionUnavailable::Rejected)
    );

    let err = transport
        .invoke_candidate(
            &sample_text(),
            &authority,
            Instant::now() + Duration::from_secs(5),
            &TestGuard::allow(),
        )
        .await
        .expect_err("uncertified release must never invoke inference");
    assert_eq!(err.reason, DecisionUnavailable::Rejected);
    assert!(!err.attempted);
    assert!(fake.recorded_calls().is_empty());
}

#[cfg(feature = "analysis")]
#[tokio::test]
async fn fake_executable_exercises_codex_and_claude_positive_flags_and_billing_modes() {
    use maekon_core::models::candidate_assessment::LocalAssessmentChoice;

    let fake = FakeOfficialCli::compile();
    let transport = SubprocessCliCandidateTransport::with_executables_and_policy(
        Some(fake.binary.clone()),
        Some(fake.binary.clone()),
        fake.certified_policy(),
        Arc::new(SubprocessAdmissionGate::new(2)),
    );
    let text = sample_text();
    let guard = TestGuard::allow();

    // Codex positive control + flag audit (no --ignore-user-config).
    fake.set_mode("codex_ok");
    let codex_auth = transport
        .observe_authority(CliCandidateSurface::CodexCli)
        .await
        .unwrap();
    assert_eq!(
        codex_auth.account_mode,
        CliAccountMode::VerifiedSubscription
    );
    let codex_ans = transport
        .invoke_candidate(
            &text,
            &codex_auth,
            Instant::now() + Duration::from_secs(5),
            &guard,
        )
        .await
        .unwrap();
    assert_eq!(
        codex_ans.choice,
        LocalAssessmentChoice::Selected("c0".into())
    );
    let codex_calls = fake.recorded_calls();
    assert_eq!(codex_calls.len(), 1);
    assert!(codex_calls[0].contains(&"--ephemeral".to_string()));
    assert!(!codex_calls[0].contains(&"--ignore-user-config".to_string()));

    // Claude positive control + flag audit (must never include --bare).
    fake.clear_calls();
    fake.set_mode("claude_ok");
    let claude_auth = transport
        .observe_authority(CliCandidateSurface::ClaudeCli)
        .await
        .unwrap();
    assert_eq!(
        claude_auth.account_mode,
        CliAccountMode::VerifiedSubscription
    );
    let claude_ans = transport
        .invoke_candidate(
            &text,
            &claude_auth,
            Instant::now() + Duration::from_secs(5),
            &guard,
        )
        .await
        .unwrap();
    assert_eq!(
        claude_ans,
        CliDecodedAnswer {
            choice: LocalAssessmentChoice::Selected("c0".into()),
            observed_model: Some("claude-sonnet-5".into()),
            usage: Some(DecisionUsage {
                input_tokens: 31,
                output_tokens: 6,
            }),
        }
    );
    let claude_calls = fake.recorded_calls();
    assert_eq!(claude_calls.len(), 1);
    assert!(!claude_calls[0].contains(&"--bare".to_string()));
    assert!(claude_calls[0].contains(&"--strict-mcp-config".to_string()));
    assert!(claude_calls[0].contains(&"--disable-slash-commands".to_string()));

    for (mode, surface, expected) in [
        (
            "codex_apikey",
            CliCandidateSurface::CodexCli,
            CliAccountMode::AuthenticatedMeteredApiKey,
        ),
        (
            "codex_unauth",
            CliCandidateSurface::CodexCli,
            CliAccountMode::Unauthenticated,
        ),
        (
            "claude_plain_loggedin",
            CliCandidateSurface::ClaudeCli,
            CliAccountMode::AuthenticatedUnknownBilling,
        ),
        (
            "claude_exit_unauth",
            CliCandidateSurface::ClaudeCli,
            CliAccountMode::Unauthenticated,
        ),
    ] {
        fake.set_mode(mode);
        let observed = transport.observe_authority(surface).await.unwrap();
        assert_eq!(observed.account_mode, expected, "{mode}");
    }
}

#[tokio::test]
async fn fake_executable_enforces_runaway_nonconsuming_malformed_tool_and_deadline_guards() {
    let fake = FakeOfficialCli::compile();
    let gate = Arc::new(SubprocessAdmissionGate::new(1));
    let transport = SubprocessCliCandidateTransport::with_executables_and_policy(
        Some(fake.binary.clone()),
        Some(fake.binary.clone()),
        fake.certified_policy(),
        Arc::clone(&gate),
    );
    let text = sample_text();
    let guard = TestGuard::allow();

    fake.set_mode("claude_ok");
    let claude_auth = transport
        .observe_authority(CliCandidateSurface::ClaudeCli)
        .await
        .unwrap();
    let mut codex_auth = claude_auth.clone();
    codex_auth.surface = CliCandidateSurface::CodexCli;
    codex_auth.pinned_model = "gpt-6.2-sol".into();

    // 1–3. Runaway stdout flood, non-consuming stdin + 429 quota, and login error (zero retries).
    for (mode, expected) in [
        ("runaway_stdout", DecisionUnavailable::ResponseTooLarge),
        ("no_consume_429", DecisionUnavailable::RateLimited),
        ("no_consume_unauth", DecisionUnavailable::Unauthorized),
    ] {
        fake.clear_calls();
        fake.set_mode(mode);
        let err = transport
            .invoke_candidate(
                &text,
                &claude_auth,
                Instant::now() + Duration::from_secs(5),
                &guard,
            )
            .await
            .unwrap_err();
        assert_eq!(err.reason, expected, "{mode}");
        assert!(err.attempted, "{mode}");
        assert_eq!(fake.recorded_calls().len(), 1, "{mode}");
    }

    // 4. Malformed/duplicate-key/missing/oversize Codex output file never falls back to stdout.
    for (mode, expected) in [
        ("codex_duplicate_key", DecisionUnavailable::InvalidResponse),
        (
            "codex_missing_file_with_valid_stdout",
            DecisionUnavailable::InvalidResponse,
        ),
        ("codex_oversize_file", DecisionUnavailable::ResponseTooLarge),
    ] {
        fake.set_mode(mode);
        let err = transport
            .invoke_candidate(
                &text,
                &codex_auth,
                Instant::now() + Duration::from_secs(5),
                &guard,
            )
            .await
            .unwrap_err();
        assert_eq!(err.reason, expected, "{mode}");
        assert!(err.attempted);
    }

    // 5. Forbidden tool activity, model fallback drift, and markdown fragment recovery rejection,
    //    all preserving already-consumed token usage.
    for (mode, expected_tokens) in [
        ("claude_forbidden_tool", (31, 6)),
        ("claude_model_drift", (31, 6)),
        ("claude_markdown_fragment", (19, 5)),
    ] {
        fake.set_mode(mode);
        let err = transport
            .invoke_candidate(
                &text,
                &claude_auth,
                Instant::now() + Duration::from_secs(5),
                &guard,
            )
            .await
            .unwrap_err();
        assert_eq!(err.reason, DecisionUnavailable::InvalidResponse, "{mode}");
        assert!(err.attempted);
        assert_eq!(
            err.usage,
            Some(DecisionUsage {
                input_tokens: expected_tokens.0,
                output_tokens: expected_tokens.1,
            }),
            "{mode}"
        );
    }

    // 6. Stalled subprocess hits original deadline -> Timeout, attempted = true.
    //    The checks before the spawn share this deadline, so leave them room on
    //    a busy machine. The stall lasts 10 seconds.
    fake.set_mode("stall");
    let timed_out = transport
        .invoke_candidate(
            &text,
            &claude_auth,
            Instant::now() + Duration::from_secs(2),
            &guard,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        timed_out.reason,
        DecisionUnavailable::Timeout | DecisionUnavailable::Expired
    ));
    assert!(timed_out.attempted);

    // 7. Saturated concurrency semaphore expires within caller deadline without spawning.
    fake.clear_calls();
    fake.set_mode("claude_ok");
    let held_permit = gate
        .acquire_with_cadence(
            SubprocessWorkloadClass::Interactive,
            maekon_core::capture_gate::host_pressure::BackpressureCadence::FullCadence,
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    let saturated = transport
        .invoke_candidate(
            &text,
            &claude_auth,
            Instant::now() + Duration::from_millis(60),
            &guard,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        saturated.reason,
        DecisionUnavailable::Expired | DecisionUnavailable::Overloaded
    ));
    assert!(!saturated.attempted);
    assert!(fake.recorded_calls().is_empty());
    drop(held_permit);

    // 8. On-disk binary digest tampering after observe_authority fails closed before spawn.
    let mut tampered = std::fs::read(&fake.binary).unwrap();
    tampered.push(0);
    let tampered_path = fake.binary.with_file_name(if cfg!(windows) {
        "tampered.exe"
    } else {
        "tampered"
    });
    std::fs::write(&tampered_path, tampered).unwrap();
    let tampered_transport = SubprocessCliCandidateTransport::with_executables_and_policy(
        Some(tampered_path.clone()),
        Some(tampered_path),
        fake.certified_policy(),
        Arc::new(SubprocessAdmissionGate::new(1)),
    );
    let digest_err = tampered_transport
        .invoke_candidate(
            &text,
            &claude_auth,
            Instant::now() + Duration::from_secs(5),
            &guard,
        )
        .await
        .unwrap_err();
    assert_eq!(digest_err.reason, DecisionUnavailable::Rejected);
    assert!(!digest_err.attempted);
}
