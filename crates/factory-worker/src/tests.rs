use super::*;
#[path = "../../test_support/seatbelt.rs"]
pub(crate) mod seatbelt;

use factory_core::*;
use factory_store::SqliteStore;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

fn script(path: &Path, contents: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{contents}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn isolated(case: &str) {
    let dir = if matches!(case, "remote" | "supervised_draft") {
        // Strict bwrap gives the fixture a private /tmp.
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        fs::create_dir_all(&target).unwrap();
        tempfile::tempdir_in(target).unwrap()
    } else {
        tempfile::tempdir().unwrap()
    };
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::fixture_process", "--nocapture"])
        .env("WORKER_FIXTURE_CASE", case)
        .env("WORKER_FIXTURE_ROOT", dir.path())
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir.path())
        .env("OPENAI_API_KEY_FIXTURE", "fixture-host-key")
        .env("ANTHROPIC_API_KEY", "unused-host-claude")
        .env("OPENAI_API_KEY", "unused-host-codex")
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{case}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
#[test]
fn supervised_draft() {
    if !seatbelt::seatbelt_blocked() {
        isolated("supervised_draft");
    }
}

macro_rules! cases {
    ($($case:ident),*)=>{$(#[test] fn $case(){isolated(stringify!($case));})*};
}
cases!(
    feature,
    bugfix,
    green_repro,
    budget,
    infra,
    symptom,
    absent_symptom,
    tree_mutation,
    branch_drift,
    remote,
    review_fix,
    altered_test,
    resume,
    fleet,
    gitlab_draft,
    recover_draft,
    skipped_draft,
    zero_budget,
    invalid_budget,
    security,
    slow_scanner,
    claude,
    managed_telemetry,
    builder_defaults,
    missing_grant,
    missing_provider,
    tamper,
    compact,
    ignored_repro
);

#[cfg(target_os = "macos")]
#[test]
fn account_failover() {
    if !seatbelt::seatbelt_blocked() {
        isolated("account_failover");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn fixture_process() {
    let Ok(case) = std::env::var("WORKER_FIXTURE_CASE") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("WORKER_FIXTURE_ROOT").unwrap())
        .canonicalize()
        .unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("scripts")).unwrap();
    let g = |args: &[&str]| runner::git(&repo, args).unwrap();
    g(&["init", "-qb", "main"]);
    g(&["config", "user.name", "fixture"]);
    g(&["config", "user.email", "fixture@example.com"]);
    fs::write(repo.join("value"), "base\n").unwrap();
    fs::write(repo.join(".gitignore"), ".local-state\n").unwrap();
    script(
        &repo.join("scripts/verify.sh"),
        "test -n \"$FACTORY_PORT_BASE\"; test ! -f needs-repair; if [ -f assigned-port ]; then grep -qx \"$FACTORY_PORT_BASE\" assigned-port || exit 1; fi; if [ -f tests/value.sh ]; then sh tests/value.sh; fi",
    );
    g(&["add", "-A"]);
    g(&["commit", "-qm", "base"]);
    if matches!(
        case.as_str(),
        "supervised_draft" | "gitlab_draft" | "recover_draft" | "skipped_draft"
    ) {
        let bare = root.join("forge.git");
        g(&["clone", "--bare", ".", bare.to_str().unwrap()]);
        g(&["remote", "add", "origin", bare.to_str().unwrap()]);
    } else {
        g(&["remote", "add", "origin", repo.to_str().unwrap()]);
    }
    let mut cfg = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    if case == "review_fix" {
        cfg = FactoryConfig::parse(
            include_str!("../../../factory.toml"),
            Some(
                r#"
                [factory]
                default_builder = 'claude'
                [[builder.routes]]
                name = 'routed-review-fix'
                blueprint = 'feature'
                cli = 'codex'
                model = 'codex-fixture'
                effort = 'medium'
                repair_effort = 'high'
            "#,
            ),
        )
        .unwrap();
    }
    let rc = cfg.repos.get_mut("factory").unwrap();
    rc.path = repo.clone();
    rc.required_tags.clear();
    rc.remote_pattern = None;
    if case == "gitlab_draft" {
        rc.host = GitHost::Gitlab;
    }
    let holdouts = root.join("holdouts");
    fs::create_dir_all(holdouts.join("factory")).unwrap();
    cfg.factory.holdouts_dir = holdouts.clone();
    cfg.factory.hydrate_worktrees = case == "resume";
    cfg.factory.heartbeat_interval_sec = 1;
    cfg.proxy.enabled = true;
    cfg.proxy.bind = ([127, 0, 0, 1], 0).into();
    let factory_root = root.clone();
    let holdout = match case.as_str() {
        "supervised_draft" | "gitlab_draft" | "recover_draft" => "test -s value",
        "budget" => "exit 1",
        "infra" => "echo private-diagnostic; exit 3",
        "symptom" => {
            "if [ ! -f repaired ]; then echo private-diagnostic; echo user-visible-symptom > \"$FACTORY_SYMPTOM_FILE\"; exit 1; fi"
        }
        "absent_symptom" => {
            "if [ ! -f repaired ]; then echo private-diagnostic; rm -f \"$FACTORY_SYMPTOM_FILE\"; exit 1; fi"
        }
        "tree_mutation" => "echo changed-by-check > mutation",
        "feature" => "echo artifact > \"$FACTORY_EVIDENCE_DIR/evidence.txt\"",
        _ => "exit 77",
    };
    script(&holdouts.join("factory/run.sh"), holdout);
    let bin = root.join("bin");
    if case == "gitlab_draft" {
        script(
            &bin.join("glab"),
            "case \"$*\" in 'mr create --draft '*) echo 'https://fixture.invalid/merge_requests/1';; *) exit 1;; esac",
        );
        script(&bin.join("gh"), "exit 78");
    }
    if case == "recover_draft" {
        script(
            &bin.join("gh"),
            r#"case "$*" in
        'pr create --draft '*) echo created >> "$(git rev-parse --git-common-dir)/requests"; exit 1;;
        'pr list '*) branch=$(git for-each-ref --format='%(refname:short)' refs/heads/factory | head -1)
            echo "[{\"headRefName\":\"$branch\",\"baseRefName\":\"main\",\"headRefOid\":\"$(git rev-parse "$branch")\",\"isCrossRepository\":false,\"isDraft\":true,\"state\":\"OPEN\",\"url\":\"https://fixture.invalid/pr/1\"}]";;
        *) exit 1;; esac"#,
        );
    }
    if case == "slow_scanner" {
        cfg.factory.lease_ttl_sec = 2;
        let real = factory_sandbox::find_on_path("gitleaks").unwrap();
        script(
            &bin.join("gitleaks"),
            &format!(
                "if [ \"$1\" = version ]; then sleep 3; fi\nexec '{}' \"$@\"",
                real.display()
            ),
        );
    } else if case != "feature" {
        // Real gitleaks is exercised in `feature`, `slow_scanner`, `e2e`, and `factory-verify`.
        // Stubbing it for unrelated runner cases avoids ~100 redundant Go binary launches.
        script(
            &bin.join("gitleaks"),
            "if [ \"$1\" = version ]; then echo 8.30.1; else echo '[]'; fi",
        );
    }
    let normal = "echo patched > value";
    let mut builder=match case.as_str(){
        "fleet"=>r#"echo "$FACTORY_PORT_BASE" > assigned-port"#,
        "tamper"=>"echo exit 0 > scripts/verify.sh",
        "compact"=>r#"case "$prompt" in *fixture-repeated-block*) echo lint-rule > lint.rb;; *) exit 1;; esac"#,
        "branch_drift"=>"git switch -qc wrong",
        "remote"=>"sleep 2; echo patched > value",
        "budget"=>"echo invoked >> value",
        "ignored_repro"=>r#"mkdir -p tests; echo 'test ! -f .local-state' > tests/value.sh; touch .local-state"#,
        "green_repro"=>r#"mkdir -p tests; echo 'exit 0' > tests/value.sh"#,
        "supervised_draft"|"bugfix"|"altered_test"|"security"=>r#"case "$prompt" in
            *'Write a minimal failing'*) mkdir -p tests; echo 'grep -qx patched value' > tests/value.sh ;;
            *) echo patched > value ;;
            esac"#,
        "review_fix"=>r#"case "$prompt" in
            *'Address these concrete BLOCK'*) effort=high; echo done > reviewed ;;
            *'Repair the following'*) effort=high; rm needs-repair ;;
            *) effort=medium; echo patched > value; touch needs-repair ;;
            esac
            case " $* " in *" -m codex-fixture -c model_reasoning_effort=\"$effort\" "*) ;; *) exit 24 ;; esac"#,
        "symptom"=>r#"case "$prompt" in
            *private-diagnostic*) exit 41 ;;
            *'Repair the following'*) case "$prompt" in *user-visible-symptom*) touch repaired ;; *) exit 42 ;; esac ;;
            *) echo patched > value ;;
            esac"#,
        "absent_symptom"=>r#"case "$prompt" in *private-diagnostic*) exit 41 ;; *'Repair the following'*) touch repaired ;; *) echo patched > value ;; esac"#,
        _=>normal,
    }.to_owned();
    if case == "altered_test" {
        builder.push_str("\ncase \"$prompt\" in *'Write a minimal failing'*) ;; *) echo 'exit 0' > tests/value.sh ;; esac");
    }
    if case == "feature" {
        builder.push_str(
            r#"
test "$OPENAI_API_KEY" = "$FACTORY_PROXY_NONCE"
test -z "${ANTHROPIC_API_KEY-}"
test "$CODEX_HOME" != "$HOME/.codex"
"#,
        );
    }
    if case == "budget" {
        builder.push_str(
            r#"
echo '{"type":"turn.completed","model":"gpt-5","usage":{"input_tokens":0,"output_tokens":100000}}'
"#,
        );
    }
    script(&bin.join("codex"), &format!("prompt=$(cat)\n{builder}"));
    let pass = r#"echo '{"verdict":"PASS","summary":"ok","findings":[]}'"#;
    let review = if case == "review_fix" {
        format!(
            "if [ ! -f reviewed ]; then echo '{{\"verdict\":\"BLOCK\",\"summary\":\"issue\",\"findings\":[{{\"severity\":\"BLOCK\",\"file\":\"value\",\"line\":1,\"title\":\"missing\",\"detail\":\"add assertion\"}}]}}'; else {pass}; fi"
        )
    } else {
        pass.into()
    };
    script(&bin.join("claude"), &format!("cat >/dev/null\n{review}"));
    if case == "claude" {
        script(
            &bin.join("claude"),
            r#"case "$*" in *'--permission-mode acceptEdits'*'--output-format json'*) ;; *) exit 1;; esac
cat >/dev/null; echo patched > value"#,
        );
        script(
            &bin.join("codex"),
            r#"cat >/dev/null
while [ "$1" != -o ]; do shift; done
echo '{"verdict":"PASS","summary":"ok","findings":[]}' > "$2"
echo '{"type":"turn.completed","model":"gpt-5-mini-review","usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":20}}'"#,
        );
    }
    if matches!(case.as_str(), "managed_telemetry" | "builder_defaults") {
        fs::create_dir(root.join(".codex")).unwrap();
        fs::write(
            root.join(".codex/config.toml"),
            "model = \"gpt-configured-fixture\"\nmodel_reasoning_effort = \"xhigh\"\n",
        )
        .unwrap();
        cfg.review
            .roles
            .get_mut(&ReviewRole::Change)
            .unwrap()
            .effort = None;
        let (model, effort, reported_model) = if case == "builder_defaults" {
            cfg.builder.defaults.insert(
                AgentCli::Codex,
                BuilderDefaults {
                    model: Some("gpt-5-mini-fixture".into()),
                    effort: Some("medium".into()),
                },
            );
            ("gpt-5-mini-fixture", "high", "unknown")
        } else {
            cfg.builder.defaults.insert(
                AgentCli::Codex,
                BuilderDefaults {
                    model: Some("gpt-selected-fixture".into()),
                    effort: Some("xhigh".into()),
                },
            );
            ("gpt-selected-fixture", "xhigh", "gpt-5-mini-fixture")
        };
        let implementation = r#"case " $* " in *' --json '*) ;; *) exit 24 ;; esac
cat >/dev/null
while [ "$1" != -o ]; do shift; done
echo 'patched' > value
echo 'implementation complete' > "$2"
echo '{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":20}}'"#;
        script(
            &bin.join("codex"),
            &format!(
                r#"case " $* " in *' -m {model} -c model_reasoning_effort="{effort}" '*) ;; *) exit 24 ;; esac
echo '{{"type":"thread.started","model":"{reported_model}"}}'
{implementation}"#,
            ),
        );
        script(
            &bin.join("claude"),
            r#"cat >/dev/null
echo '{"type":"result","is_error":false,"structured_output":{"verdict":"PASS","summary":"ok","findings":[]},"effortLevel":"medium","total_cost_usd":0.125,"usage":{"input_tokens":20,"cache_read_input_tokens":40,"cache_creation_input_tokens":10,"output_tokens":10},"modelUsage":{"claude-sonnet-5-fixture":{"outputTokens":10}}}'"#,
        );
    }
    if case == "account_failover" {
        script(
            &bin.join("codex"),
            r#"
cat >/dev/null
test -z "${OPENAI_API_KEY_FIXTURE-}${ANTHROPIC_API_KEY-}"
if [ -f "$CODEX_HOME/auth.json" ]; then
    grep -q 'fixture-pro' "$CODEX_HOME/auth.json"
    echo '{"type":"turn.failed","error":{"code":"usage_limit_reached"}}'
    exit 1
fi
test "$OPENAI_API_KEY" = "$FACTORY_PROXY_NONCE"
echo patched > value
"#,
        );
        script(
            &bin.join("claude"),
            r#"
cat >/dev/null
case "$*" in *'--setting-sources user'*) ;; *) exit 26;; esac
if grep -q 'fixture-first' "$CLAUDE_CONFIG_DIR/.credentials.json"; then
    echo "{\"type\":\"result\",\"is_error\":true,\"result\":\"You've hit your limit\"}"
    exit 0
fi
grep -q 'fixture-second' "$CLAUDE_CONFIG_DIR/.credentials.json"
echo '{"verdict":"PASS","summary":"ok","findings":[]}'
"#,
        );
    }
    let kind = if matches!(
        case.as_str(),
        "supervised_draft" | "bugfix" | "green_repro" | "altered_test" | "ignored_repro"
    ) {
        BlueprintKind::Bugfix
    } else if case == "compact" {
        BlueprintKind::Compact
    } else if case == "security" {
        BlueprintKind::Security
    } else {
        BlueprintKind::Feature
    };
    let mut run = NewRun::new(
        "factory",
        "fixture change",
        kind,
        RiskTier::T1,
        AgentCli::Codex,
    );
    if case == "claude" {
        run.builder = AgentCli::Claude;
    }
    if case == "review_fix" {
        cfg.route_builder(&mut run, None);
    }
    if case == "builder_defaults" {
        run.options.execution.effort = Some("high".into());
    }
    run.options.unsafe_no_sandbox = case != "remote"
        && (case != "feature" || !cfg!(target_os = "macos") || seatbelt::seatbelt_blocked());
    if case == "account_failover" {
        run.options.unsafe_no_sandbox = false;
        run.options.execution.skip_holdout = true;
    }
    if case == "budget" {
        run.options.budget.max_budget_usd = Some(0.5);
        run.options.execution.no_gate = true;
    }
    if case == "zero_budget" {
        run.options.budget.max_budget_usd = Some(0.0);
    }
    if case == "invalid_budget" {
        run.options.execution.no_proxy = true;
        run.options.budget.max_budget_usd = Some(1.);
    }
    run.options.draft_pr = matches!(
        case.as_str(),
        "supervised_draft" | "gitlab_draft" | "skipped_draft" | "recover_draft"
    );
    if case == "supervised_draft" {
        run.options.unsafe_no_sandbox = false;
        run.options.execution.full = true;
        run.risk_tier = RiskTier::T2;
        run.issue = Some(serde_json::json!({
            "host":"github","number":14,"state":"OPEN","title":"Incorrect value",
            "body":"Regression","labels":["approved"],"url":"https://fixture.invalid/issues/14",
            "supervision":{"paths":["value","tests/value.sh"],"label":"approved","deadline":chrono::Utc::now().timestamp()+3600}
        }));
        script(
            &bin.join("gh"),
            r#"case "$*" in
        'issue view 14 '*) echo '{"number":14,"state":"OPEN","title":"Incorrect value","body":"Regression","labels":["approved"],"url":"https://fixture.invalid/issues/14"}';;
        'pr create --draft '*"Related issue #14"*) echo 'https://fixture.invalid/pull/15';;
        *) exit 1;; esac"#,
        );
    }
    let store = Arc::new(SqliteStore::open(root.join("db")).unwrap());
    if case == "compact" {
        let seed = NewRun::new(
            "factory",
            "prior review",
            BlueprintKind::Feature,
            RiskTier::T1,
            AgentCli::Claude,
        );
        store.enqueue(&seed).unwrap();
        let reg = crate::remote::registration("fixture-seed", &cfg);
        store.register_worker(&reg).unwrap();
        let lease = store
            .acquire_lease(seed.run_id, "fixture-seed", 30)
            .unwrap()
            .unwrap();
        let turn = Turn {
            account_id: None,
            turn_id: Uuid::new_v4(),
            role: TurnRole::Reviewer(ReviewRole::Change),
            cli: AgentCli::Codex,
            model: String::new(),
            effort: None,
            verdict: Some(ReviewVerdict::Block),
            usage: UsageMetrics::default(),
        };
        store
            .record_turn(
                &lease,
                &turn,
                &[StructuredFinding {
                    severity: FindingSeverity::Block,
                    file: "value".into(),
                    line: 1,
                    title: "fixture-repeated-block".into(),
                    detail: "missing rule".into(),
                }],
            )
            .unwrap();
        store.complete_run(&lease, RunStatus::Block, None).unwrap();
    }
    let cfg = Arc::new(cfg);
    if case == "remote" {
        return remote_fixture(&root, cfg, run, store).await;
    }
    let mut opts = RunTaskOptions::new(factory_root.clone(), cfg, run.clone());
    if case != "missing_provider" {
        opts.lease_credentials = Some(Arc::new(fixture_credentials(&case).await));
    }
    if case == "invalid_budget" {
        let err = run_factory_task(opts, store.as_ref()).await.unwrap_err();
        assert!(matches!(err, WorkerError::Invalid(s) if s.contains("proxy accounting")));
        assert!(store.turns(run.run_id).unwrap().is_empty());
        assert!(store.get_run(run.run_id).unwrap().is_none());
        return;
    }
    if case == "fleet" {
        let jobs = (0..2)
            .map(|_| {
                let mut r = run.clone();
                r.run_id = Uuid::new_v4();
                r.worktree_key = r.run_id.to_string();
                FleetTaskSpec { request: r }
            })
            .collect();
        let mut opts = opts;
        Arc::make_mut(&mut opts.config).factory.heavy_build_slots = 2;
        let outcomes = run_factory_fleet(opts, jobs, store.clone()).await.unwrap();
        let ports = outcomes
            .into_iter()
            .map(|r| {
                let r = r.unwrap();
                assert_eq!(r.proof.status, RunStatus::Pass);
                fs::read_to_string(
                    root.join("worktrees/factory")
                        .join(r.proof.run_id.to_string())
                        .join("assigned-port"),
                )
                .unwrap()
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ports.len(), 2);
        return;
    }
    let result = if case == "recover_draft" {
        let failed = run_factory_task(opts.clone(), store.as_ref())
            .await
            .unwrap();
        assert!(failed.proof.commit_sha.is_some() && failed.proof.pr_url.is_none());
        let recovered = resume_factory_task(ResumeTaskOptions { options: opts }, store.as_ref())
            .await
            .unwrap();
        assert_eq!(
            recovered.proof.pr_url.as_deref(),
            Some("https://fixture.invalid/pr/1")
        );
        assert_eq!(recovered.proof.commit_sha, failed.proof.commit_sha);
        assert_eq!(
            fs::read_to_string(repo.join(".git/requests")).unwrap(),
            "created\n"
        );
        recovered
    } else if case == "resume" {
        store.enqueue(&run).unwrap();
        let meta = factory_verify::create_worktree(
            &root.join("worktrees"),
            "factory",
            opts.config.repos.get("factory").unwrap(),
            run.run_id,
            "prior attempt",
            "factory",
        )
        .unwrap();
        fs::write(meta.worktree_dir.join("prior"), "existing changes").unwrap();
        for file in ["pyproject.toml", "uv.lock"] {
            fs::write(meta.worktree_dir.join(file), "").unwrap();
        }
        script(&bin.join("uv"), "touch hydration-ran");
        let result = resume_factory_task(ResumeTaskOptions { options: opts }, store.as_ref())
            .await
            .unwrap();
        assert!(!meta.worktree_dir.join("hydration-ran").exists());
        assert!(
            store
                .events(run.run_id)
                .unwrap()
                .iter()
                .any(|e| e.phase == RunPhase::Hydrating && e.message.contains("hydration skipped"))
        );
        result
    } else {
        run_factory_task(opts, store.as_ref()).await.unwrap()
    };
    let p = &result.proof;
    let turns = store.turns(run.run_id).unwrap();
    let builders = turns.iter().filter(|t| t.role == TurnRole::Builder).count();
    if case == "account_failover" {
        assert_eq!((builders, turns.len()), (2, 4));
        assert_account_events(&p.account_events);
    }
    if matches!(case.as_str(), "managed_telemetry" | "builder_defaults") {
        assert_eq!(turns.len(), 2);
        let builder = turns.iter().find(|t| t.role == TurnRole::Builder).unwrap();
        let reviewer = turns
            .iter()
            .find(|t| matches!(t.role, TurnRole::Reviewer(_)))
            .unwrap();
        assert_eq!(builder.model, "gpt-5-mini-fixture");
        let effort = if case == "builder_defaults" {
            "high"
        } else {
            "xhigh"
        };
        assert_eq!(builder.effort.as_deref(), Some(effort));
        assert_eq!(reviewer.model, "claude-sonnet-5-fixture");
        assert_eq!(reviewer.effort.as_deref(), Some("medium"));
        assert_eq!(builder.usage.cached_input_tokens, 80);
        assert_eq!(reviewer.usage.cached_input_tokens, 40);
        assert_eq!((p.cost.input_tokens, p.cost.output_tokens), (170, 30));
        assert!((p.cost.total_usd - 0.125047).abs() < 1e-12);
        let stats = store.get_stats(Some("factory"), 1).unwrap();
        assert_eq!(stats.total_usage.input_tokens, 170);
        assert_eq!(stats.total_usage.cached_input_tokens, 120);
        assert_eq!(stats.total_usage.output_tokens, 30);
        assert!((stats.builder_cost_usd - 0.000047).abs() < 1e-12);
        assert_eq!(stats.reviewer_cost_usd, 0.125);
    }
    if case == "claude" {
        let reviewer = turns
            .iter()
            .find(|t| matches!(t.role, TurnRole::Reviewer(_)))
            .unwrap();
        assert_eq!(reviewer.model, "gpt-5-mini-review");
        assert_eq!((p.cost.input_tokens, p.cost.output_tokens), (100, 20));
        assert!((p.cost.total_usd - 0.000047).abs() < 1e-12);
    }
    if case == "gitlab_draft" {
        assert!(p.pr_url.as_ref().unwrap().contains("merge_requests"));
        assert_eq!(
            Some(g(&[
                "rev-parse",
                &format!("refs/heads/{}", p.branch.as_ref().unwrap())
            ])),
            p.commit_sha
        );
    }
    if case == "supervised_draft" {
        assert_eq!(p.status, RunStatus::Pass, "{p:?}");
        assert_eq!(p.risk_tier, RiskTier::T2);
        assert_eq!(p.pr_url.as_deref(), Some("https://fixture.invalid/pull/15"));
    }
    let expected = match case.as_str() {
        "missing_grant" | "missing_provider" => {
            assert!(turns.is_empty());
            let report = fs::read_to_string(result.run_dir.join("report.md")).unwrap();
            assert!(report.contains("Settings > Providers"), "{report}");
            RunStatus::InfraError
        }
        "zero_budget" => {
            assert!(turns.is_empty());
            RunStatus::BudgetExceeded
        }
        "green_repro" | "ignored_repro" => {
            assert_eq!(builders, 2);
            assert_eq!(p.repro.base_failed, Some(false));
            RunStatus::FailRepro
        }
        "budget" => {
            assert_eq!(builders, 1);
            assert_eq!(turns.len(), 1);
            assert_eq!(p.cost.total_usd, 1.);
            RunStatus::BudgetExceeded
        }
        "infra" => {
            assert_eq!(builders, 1);
            assert!(p.holdout.infra_error);
            RunStatus::InfraError
        }
        "skipped_draft" => {
            assert!(p.commit_sha.is_none() && p.pr_url.is_none());
            assert!(
                p.verification_attempts
                    .last()
                    .unwrap()
                    .blockers
                    .iter()
                    .any(|b| b.contains("Skipped"))
            );
            RunStatus::FailVerify
        }
        "tree_mutation" => RunStatus::FailTreeMutated,
        "tamper" => {
            assert!(!p.verify.tamper_ok);
            RunStatus::FailVerify
        }
        "branch_drift" => RunStatus::FailBranchDrift,
        "altered_test" => {
            assert_eq!(p.repro.patched_passed, Some(false));
            RunStatus::FailVerify
        }
        "symptom" | "absent_symptom" => {
            assert_eq!(builders, 2);
            RunStatus::Pass
        }
        _ => RunStatus::Pass,
    };
    assert_eq!(
        p.status,
        expected,
        "{}",
        fs::read_to_string(result.run_dir.join("report.md")).unwrap()
    );
    if p.status == RunStatus::Pass {
        let wt = factory_root
            .join("worktrees/factory")
            .join(run.run_id.to_string());
        assert_eq!(
            Some(runner::git(&wt, &["rev-parse", "HEAD^{tree}"]).unwrap()),
            p.verified_tree_sha
        );
        assert_eq!(
            Some(runner::git(&wt, &["rev-parse", "HEAD"]).unwrap()),
            p.commit_sha
        );
        if matches!(case.as_str(), "managed_telemetry" | "builder_defaults") {
            assert_eq!(
                runner::git(&wt, &["log", "-1", "--format=%B"]).unwrap(),
                "fixture change\n\nCo-Authored-By: Codex (gpt-5-mini-fixture) <noreply@openai.com>\n\
                 Reviewed-by: Claude (claude-sonnet-5-fixture, change) <noreply@anthropic.com>"
            );
        }
        assert!(p.review.ok && p.verify.ok && p.holdout.ok);
        assert!(p.review.results.iter().all(|r| r.cli != run.builder));
    } else {
        assert!(p.commit_sha.is_none());
    }
    if matches!(case.as_str(), "supervised_draft" | "bugfix" | "security") {
        assert_eq!(
            (p.repro.base_failed, p.repro.patched_passed),
            (Some(true), Some(true))
        );
    }
    if case == "review_fix" {
        let routing = p.builder_routing.as_ref().unwrap();
        assert_eq!(routing.rule.as_deref(), Some("routed-review-fix"));
        assert_eq!(routing.cli, AgentCli::Codex);
        let efforts = turns
            .iter()
            .filter(|turn| turn.role == TurnRole::Builder)
            .map(|turn| turn.effort.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(efforts, [Some("medium"), Some("high"), Some("high")]);
        assert!(
            p.review
                .results
                .iter()
                .any(|review| review.cli == AgentCli::Claude)
        );
        let events = store.events(run.run_id).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.message.contains("routed-review-fix"))
        );
        for phase in [RunPhase::Repairing, RunPhase::ReviewFixing] {
            assert!(
                events.iter().any(|event| event.phase == phase
                    && event.message.contains("repair effort \"high\""))
            );
        }
        assert_eq!(
            store
                .findings(None, Some(run.run_id), Some(FindingSeverity::Block), 100)
                .unwrap()
                .len(),
            1
        );
    }
    if case == "feature" {
        assert_eq!(p.holdout.evidence.len(), 1);
    }
    let file = fs::read(result.run_dir.join("proof-packet.json")).unwrap();
    assert_eq!(
        store
            .get_artifact(&result.artifact_sha)
            .unwrap()
            .unwrap()
            .bytes,
        file
    );
    assert_eq!(serde_json::from_slice::<ProofPacket>(&file).unwrap(), *p);
    assert_eq!(
        store
            .get_run(run.run_id)
            .unwrap()
            .unwrap()
            .proof_packet
            .as_ref(),
        Some(p)
    );
    assert!(
        store
            .workers(5, 10)
            .unwrap()
            .iter()
            .all(|w| w.active_run_id.is_none())
    );
}

fn oauth_grant(provider: AgentCli, instance_id: &str) -> LeaseCredentialGrant {
    LeaseCredentialGrant::ManagedAccessToken {
        provider,
        instance_id: instance_id.into(),
        access_token: format!("fixture-{instance_id}"),
        id_token: None,
        account_id: None,
        email: None,
        token_mode: Some("chatgpt_auth_json".into()),
        expires_at: chrono::Utc::now().timestamp() + 3600,
    }
}

fn relay_grant(provider: AgentCli, instance_id: &str) -> LeaseCredentialGrant {
    LeaseCredentialGrant::CoordinatorProxy {
        instance_id: instance_id.into(),
        provider,
        relay_path: "/relay".into(),
        lease_token: "fixture-lease".into(),
        expires_at: chrono::Utc::now().timestamp() + 3600,
    }
}

/// Local fixtures exercise the same managed grants and scoped relay as a remote worker.
async fn fixture_credentials(case: &str) -> HttpLeaseCredentialProvider {
    use axum::{Json, Router, routing::post};
    let missing = case == "missing_grant";
    let rotate = case == "account_failover";
    let supervised = case == "supervised_draft";
    let app = Router::new()
        .route(
            "/api/v1/worker/leases/{run_id}/credentials",
            post(move |Json(req): Json<LeaseCredentialRequest>| async move {
                use axum::response::IntoResponse;
                let provider = req.provider;
                if missing || provider == AgentCli::Antigravity {
                    return axum::http::StatusCode::NO_CONTENT.into_response();
                }
                let oauth = match (rotate, provider, req.tried_instance_ids.is_empty()) {
                    _ if supervised => Some("supervised"),
                    (true, AgentCli::Codex, true) => Some("pro"),
                    (true, AgentCli::Claude, true) => Some("first"),
                    (true, AgentCli::Claude, false) => Some("second"),
                    _ => None,
                };
                let grant = if let Some(id) = oauth {
                    oauth_grant(provider, id)
                } else {
                    relay_grant(provider, "relay")
                };
                Json(grant).into_response()
            }),
        )
        .route(
            "/api/v1/worker/leases/{run_id}/quota-hit",
            post(|| async {}),
        );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    HttpLeaseCredentialProvider::new(base, "fixture-worker", None).unwrap()
}

fn assert_account_events(events: &[String]) {
    assert_eq!(
        events,
        [
            "provider account Codex/coord:pro active for builder",
            "provider account Codex/coord:pro cooldown for 300s (builder)",
            "provider account Codex/coord:relay active for builder",
            "provider account Claude/coord:first active for reviewer Change",
            "provider account Claude/coord:first cooldown for 300s (reviewer Change)",
            "provider account Claude/coord:second active for reviewer Change",
        ]
    );
}

async fn remote_fixture(
    root: &Path,
    cfg: Arc<FactoryConfig>,
    run: NewRun,
    store: Arc<SqliteStore>,
) {
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let executable = root.join("fixture-factory");
    fs::write(&executable, "old fixture image").unwrap();
    let asset = upgrade::release_asset().ok();
    let next = b"new fixture image";
    let blocked = seatbelt::seatbelt_blocked();
    let (expected_status, expected_turns, min_beats, min_events) = if blocked {
        (RunStatus::Error, 1, 1, 2)
    } else {
        (RunStatus::Pass, 2, 2, 4)
    };
    let id = run.run_id;
    let update = asset.map(|name| ReleaseManifest {
        target_version: "next-fixture-build".into(),
        sha256: [(name.into(), sha256(next))].into(),
    });
    let remote = RemoteWorkerConfig {
        server: format!("http://{}", listener.local_addr().unwrap()),
        token: Some("fixture-bearer".into()),
        worker_id: "fixture-worker".into(),
        config: cfg,
        factory_root: root.into(),
        poll_interval: Duration::from_millis(20),
        upgrade_executable: asset.map(|_| executable.clone()),
        extra_tags: vec![],
        health_bind: None,
    };
    let done = Arc::new(tokio::sync::Notify::new());
    let wait = done.clone();
    let server = tokio::spawn(async move {
        let coordinator = SqliteStore::open(root_db_for_mock()).unwrap();
        coordinator.enqueue(&run).unwrap();
        let mut beats = 0;
        let mut events = 0;
        let mut claimed = None::<Lease>;
        let mut retry_turn = true;
        let mut retry_completion = true;
        let mut completed = false;
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            let mut request = String::new();
            if io.read_line(&mut request).await.unwrap() == 0 {
                continue;
            }
            let mut headers = String::new();
            loop {
                let mut l = String::new();
                io.read_line(&mut l).await.unwrap();
                if l == "\r\n" {
                    break;
                }
                headers.push_str(&l.to_ascii_lowercase());
            }
            if request.starts_with("GET / ") {
                io.get_mut()
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                continue;
            }
            assert!(
                headers.contains("authorization: bearer fixture-bearer"),
                "fixture request {request:?}, header names {:?}",
                headers
                    .lines()
                    .map(|s| s.split(':').next())
                    .collect::<Vec<_>>()
            );
            if let Some(asset) = asset
                && request.starts_with(&format!("GET /api/v1/release/next-fixture-build/{asset} "))
            {
                assert!(completed, "upgraded before completion was acknowledged");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    next.len()
                );
                io.get_mut().write_all(response.as_bytes()).await.unwrap();
                io.get_mut().write_all(next).await.unwrap();
                break;
            }
            let size: usize = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut bytes = vec![0; size];
            io.read_exact(&mut bytes).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let path = request.split_whitespace().nth(1).unwrap();
            if path.starts_with("/api/v1/worker/auth-jobs/") {
                io.get_mut()
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                continue;
            }
            let value = match path.rsplit('/').next().unwrap() {
                "register" => {
                    coordinator
                        .register_worker(&serde_json::from_value(body).unwrap())
                        .unwrap();
                    json!({})
                }
                "claim" => {
                    let Some(c) = coordinator
                        .claim_next_run("fixture-worker", &[], 90)
                        .unwrap()
                    else {
                        io.get_mut()
                            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                            .await
                            .unwrap();
                        continue;
                    };
                    claimed = Some(c.lease.clone());
                    json!(c)
                }
                "heartbeat" => {
                    let leases = body["leases"].as_array().unwrap();
                    for lease in leases {
                        let l: Lease = serde_json::from_value(lease.clone()).unwrap();
                        assert_eq!(l.token, claimed.as_ref().unwrap().token);
                        coordinator.renew_lease(&l, 90).unwrap();
                        beats += 1;
                    }
                    // Advertise during active beats too to verify the worker's own idle guard.
                    let advertised = update.as_ref().filter(|_| claimed.is_some());
                    json!({"leases":leases,"lost_run_ids":[],"lease_ttl_sec":90,"update":advertised})
                }
                "turns" => {
                    let lease = serde_json::from_value(body["lease"].clone()).unwrap();
                    coordinator
                        .record_turn(
                            &lease,
                            &serde_json::from_value(body["turn"].clone()).unwrap(),
                            &serde_json::from_value::<Vec<_>>(body["findings"].clone()).unwrap(),
                        )
                        .unwrap();
                    if retry_turn {
                        retry_turn = false;
                        io.get_mut().write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                        continue;
                    }
                    json!(coordinator.get_run(run.run_id).unwrap().unwrap().usage)
                }
                "events" => {
                    assert_eq!(
                        body["lease"]["token"],
                        json!(claimed.as_ref().unwrap().token)
                    );
                    events += 1;
                    json!({})
                }
                "credentials" => {
                    let cli = serde_json::from_value(body["provider"].clone()).unwrap();
                    if cli == AgentCli::Claude {
                        assert!(
                            !retry_turn,
                            "review started before the builder turn was posted"
                        );
                    }
                    json!(oauth_grant(cli, "fixture-remote"))
                }
                "complete" => {
                    assert_eq!(coordinator.turns(run.run_id).unwrap().len(), expected_turns);
                    if retry_completion {
                        retry_completion = false;
                        io.get_mut().write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                        continue;
                    }
                    assert_eq!(body["status"], json!(expected_status));
                    assert_eq!(body["proof"]["run_id"], json!(run.run_id));
                    assert_eq!(body["turns"].as_array().unwrap().len(), expected_turns);
                    let lease = claimed.as_ref().unwrap();
                    for t in body["turns"].as_array().unwrap() {
                        coordinator
                            .record_turn(
                                lease,
                                &serde_json::from_value(t["turn"].clone()).unwrap(),
                                &serde_json::from_value::<Vec<StructuredFinding>>(
                                    t["findings"].clone(),
                                )
                                .unwrap(),
                            )
                            .unwrap();
                    }
                    coordinator
                        .complete_run(
                            lease,
                            expected_status,
                            Some(&serde_json::from_value(body["proof"].clone()).unwrap()),
                        )
                        .unwrap();
                    assert!(beats >= min_beats && events >= min_events);
                    completed = true;
                    json!({})
                }
                _ => panic!("unexpected {request}"),
            };
            let json = value.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                json.len()
            );
            io.get_mut().write_all(response.as_bytes()).await.unwrap();
            if completed && asset.is_none() {
                done.notify_one();
                break;
            }
        }
    });
    tokio::time::timeout(
        Duration::from_secs(35),
        run_remote_worker(remote, store.clone(), wait.notified()),
    )
    .await
    .unwrap()
    .unwrap();
    server.await.unwrap();
    if blocked {
        let turns = store.turns(id).unwrap();
        let log = root.join(format!("runs/factory-{id}/turn-{}.log", turns[0].turn_id));
        assert!(
            fs::read_to_string(log)
                .unwrap()
                .contains(seatbelt::SEATBELT_REJECTION)
        );
        let wt = root.join("worktrees/factory").join(id.to_string());
        assert_eq!(fs::read_to_string(wt.join("value")).unwrap(), "base\n");
    }
    if asset.is_some() {
        assert_eq!(fs::read(executable).unwrap(), next);
    }
}
fn root_db_for_mock() -> PathBuf {
    PathBuf::from(std::env::var_os("WORKER_FIXTURE_ROOT").unwrap()).join("coordinator.sqlite")
}

#[tokio::test]
async fn builder_records_incremental_proxy_usage() {
    use factory_proxy::{ProxyConfigRuntime, ProxyServer};
    use std::{collections::BTreeMap, os::unix::process::ExitStatusExt, process::Output};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut calls = 0;
        while calls < 2 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            if !line.starts_with("POST /v1/responses ") {
                continue;
            }
            let mut size = 0;
            loop {
                line.clear();
                if io.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    size = n.trim().parse().unwrap();
                }
            }
            io.read_exact(&mut vec![0u8; size]).await.unwrap();
            let body = r#"{"model":"gpt-5-fixture","usage":{"input_tokens":12,"input_tokens_details":{"cached_tokens":8},"output_tokens":3}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            io.get_mut().write_all(response.as_bytes()).await.unwrap();
            calls += 1;
        }
    });
    struct MeteredBackend;
    impl SandboxBackend for MeteredBackend {
        fn platform(&self) -> SandboxPlatform {
            SandboxPlatform::MacOsSeatbelt
        }
        fn run<'a>(
            &'a self,
            spec: &'a SandboxSpec,
            cmd: SandboxedCommand,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = std::result::Result<Output, SandboxError>> + Send + 'a>,
        > {
            Box::pin(async move {
                let SandboxNetwork::ProxyOnly(addr) = spec.policy.network else {
                    panic!("missing proxy fence")
                };
                assert_eq!(cmd.env["FACTORY_PROXY_NONCE"], cmd.env["OPENAI_API_KEY"]);
                assert!(
                    cmd.args
                        .iter()
                        .any(|a| a == "--dangerously-bypass-approvals-and-sandbox")
                );
                assert_eq!(cmd.stdin.as_deref(), Some(b"fixture".as_slice()));
                let response = reqwest::Client::new()
                    .post(format!("http://{addr}/openai/v1/responses"))
                    .bearer_auth(&cmd.env["OPENAI_API_KEY"])
                    .json(&serde_json::json!({"model":"gpt-5", "reasoning":{"effort":"high"}}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                response.bytes().await.unwrap();
                let last = cmd.args.iter().position(|arg| arg == "-o").unwrap() + 1;
                fs::write(&cmd.args[last], &cmd.env["FACTORY_PROXY_NONCE"]).unwrap();
                Ok(Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: br#"{"type":"turn.completed","usage":{"input_tokens":900,"output_tokens":800}}"#.to_vec(),
                    stderr: vec![],
                })
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = ProxyConfigRuntime::new(([127, 0, 0, 1], 0).into());
    let total = BudgetPolicy {
        max_budget_usd: Some(1.),
    };
    runtime.budget = total.remaining(0.75);
    runtime.pricing.set(
        "gpt-5",
        factory_proxy::ModelPrice {
            input_per_mtok: 0.,
            cached_input_per_mtok: 0.,
            output_per_mtok: 125000. / 3.,
        },
    );
    let proxy = ProxyServer::start(runtime).await.unwrap();
    let spec = SandboxSpec {
        worktree: dir.path().into(),
        policy: SandboxPolicy {
            mode: SandboxMode::Strict,
            readable: vec![],
            writable: vec![],
            deny_read: vec![],
            deny_write: vec![],
            network: SandboxNetwork::Denied,
        },
    };
    let log = dir.path().join("turn.log");
    let env = BTreeMap::new();
    let mut opts = BuilderTurnOptions {
        cli: AgentCli::Codex,
        prompt: "fixture",
        model: None,
        effort: None,
        budget: BudgetPolicy::default(),
        spent_usd: 0.,
        proxy_server: Some(&proxy),
        pricing: &factory_proxy::PricingTable::default(),
        tool_env: &env,
        log_path: &log,
        timeout: Duration::from_secs(5),
    };
    let grant = || {
        crate::accounts::prepare_coordinator_proxy_turn_auth(
            AgentCli::Codex,
            crate::accounts::CoordinatorProxyGrant {
                instance_id: "fixture".into(),
                lease_token: "fixture-upstream".into(),
                upstream: upstream.clone(),
            },
            &spec,
            &proxy,
            true,
        )
        .unwrap()
    };
    for _ in 0..2 {
        let auth = grant();
        let turn = crate::builder::run_builder_turn_with_auth(&opts, &MeteredBackend, &auth)
            .await
            .unwrap();
        assert!(
            !fs::read_to_string(&log)
                .unwrap()
                .contains(&auth.env["FACTORY_PROXY_NONCE"])
        );
        assert_eq!(turn.status, RunStatus::Pass);
        assert_eq!(turn.model, "gpt-5-fixture");
        assert_eq!(turn.effort.as_deref(), Some("high"));
        assert_eq!((turn.usage.input_tokens, turn.usage.output_tokens), (12, 3));
        assert_eq!(turn.usage.cached_input_tokens, 8);
        assert!(turn.usage.cost_usd > 0.);
        assert_eq!(turn.last_message, "[redacted]");
        opts.spent_usd += turn.usage.cost_usd;
    }
    assert_eq!(0.75 + proxy.usage().cost_usd, 1.);
    let auth = grant();
    let handle = proxy.handle();
    let denied = reqwest::Client::new()
        .post(format!("http://{}/openai/v1/responses", handle.listen_addr))
        .bearer_auth(&auth.env["OPENAI_API_KEY"])
        .json(&serde_json::json!({"model":"gpt-5"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::PAYMENT_REQUIRED);
    opts.budget.max_budget_usd = Some(opts.spent_usd);
    let stopped = crate::builder::run_builder_turn_with_auth(&opts, &MeteredBackend, &auth)
        .await
        .unwrap();
    assert_eq!(stopped.status, RunStatus::BudgetExceeded);
    assert!(!stopped.launched);
    assert_eq!(proxy.usage().input_tokens, 24);
    proxy.shutdown().await;
    server.await.unwrap();
}
