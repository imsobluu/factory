use factory_core::*;
use serde_json::json;
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

const BASE: &str = include_str!("../../../factory.toml");

#[test]
fn shipped_config_and_deep_local_overlay() {
    let root = tempdir().unwrap();
    fs::write(root.path().join("factory.toml"), BASE).unwrap();
    let base = FactoryConfig::load(root.path()).unwrap();
    assert_eq!(base.factory.sandbox_mode, SandboxMode::Strict);
    assert_eq!(base.repos["factory"].host, GitHost::Github);
    fs::write(
        root.path().join("factory.local.toml"),
        r#"
[repos.factory]
path="custom"
required_tags=["custom"]
[repos.example-gitlab]
path="gitlab-app"
host="gitlab"
public=false
default_branch="main"
build_class="light"
required_tags=[]
risk_tier="t1"
ui_globs=[]
security_globs=[]
remote_pattern="example/gitlab-app"
[review.roles.change]
model="review-model"
[fleet.devices.macbook-pro]
max_concurrency=3
"#,
    )
    .unwrap();
    let cfg = FactoryConfig::load(root.path()).unwrap();
    assert_eq!(cfg.repos["factory"].path, root.path().join("custom"));
    assert_eq!(cfg.repos["factory"].required_tags, ["custom"]);
    assert_eq!(cfg.repos["example-gitlab"].host, GitHost::Gitlab);
    assert_eq!(
        cfg.repos["factory"].security_globs,
        base.repos["factory"].security_globs
    );
    assert_eq!(
        cfg.review.roles[&ReviewRole::Change].effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        cfg.review.roles[&ReviewRole::Change].model.as_deref(),
        Some("review-model")
    );
    assert_eq!(cfg.fleet.devices["macbook-pro"].max_concurrency, 3);
    assert!(cfg.factory.holdouts_dir.is_absolute());
}

#[test]
fn config_rejects_invalid_overlay_types_typos_globs_versions_and_timeouts() {
    for overlay in [
        "version=1",
        "[factory]\nsandbox_mode='permissive'",
        "[factory]\nlease_ttl_sec=5",
        "[factory]\ndefault_concurrency=0",
        "[proxy]\nenabeld=false",
        "[repos.factory]\nui_globs=['[']",
        "[repos.factory]\npath=23",
        "[",
    ] {
        assert!(
            FactoryConfig::parse(BASE, Some(overlay)).is_err(),
            "{overlay}"
        );
    }
    let root = tempdir().unwrap();
    assert!(FactoryConfig::load(root.path()).is_err());
    fs::write(root.path().join("factory.toml"), BASE).unwrap();
    fs::create_dir(root.path().join("factory.local.toml")).unwrap();
    assert!(FactoryConfig::load(root.path()).is_err());
}

#[test]
fn worktree_gc_config_defaults_and_overrides() {
    let base = FactoryConfig::parse(BASE, None).unwrap();
    assert!(base.factory.worktree_gc_enabled);
    assert_eq!(base.factory.worktree_retention_hours, 24);
    assert_eq!(base.factory.failed_worktree_retention_hours, 72);
    assert!(
        !base
            .catalog_toml()
            .unwrap()
            .contains("worktree_retention_hours")
    );

    let config = FactoryConfig::parse(
        BASE,
        Some("[factory]\nworktree_gc_enabled=false\nworktree_retention_hours=12\nfailed_worktree_retention_hours=48"),
    )
    .unwrap();
    let restored = FactoryConfig::parse(&config.catalog_toml().unwrap(), None).unwrap();
    assert!(!restored.factory.worktree_gc_enabled);
    assert_eq!(restored.factory.worktree_retention_hours, 12);
    assert_eq!(restored.factory.failed_worktree_retention_hours, 48);
    for key in [
        "worktree_retention_hours",
        "failed_worktree_retention_hours",
    ] {
        assert!(FactoryConfig::parse(BASE, Some(&format!("[factory]\n{key}=0"))).is_err());
    }
}

#[test]
fn scheduling_config_defaults_overrides_and_catalog_round_trip() {
    let defaults = FactoryConfig::parse(BASE, None).unwrap();
    assert_eq!(defaults.factory.scheduling.max_mem_usage_pct, 85);
    assert_eq!(defaults.factory.scheduling.min_free_disk_pct, 10);
    assert_eq!(defaults.fleet.devices["macbook-pro"].weight.get(), 1);
    let catalog = defaults.catalog_toml().unwrap();
    assert!(!catalog.contains("[factory.scheduling]"));
    assert!(!catalog.contains("weight ="));
    assert!(!catalog.contains("host_group"));

    let overlay =
        "[factory.scheduling]\nmax_mem_usage_pct=72\n[fleet.devices.macbook-pro]\nweight=3";
    let config = FactoryConfig::parse(BASE, Some(overlay)).unwrap();
    let catalog = config.catalog_toml().unwrap();
    let round_trip = FactoryConfig::parse(&catalog, None).unwrap();
    assert_eq!(round_trip.factory.scheduling.max_mem_usage_pct, 72);
    assert_eq!(round_trip.factory.scheduling.min_free_disk_pct, 10);
    assert_eq!(round_trip.fleet.devices["macbook-pro"].weight.get(), 3);

    for overlay in [
        "[factory.scheduling]\nmax_mem_usage_pct=0",
        "[factory.scheduling]\nmax_mem_usage_pct=101",
        "[factory.scheduling]\nmin_free_disk_pct=101",
        "[fleet.devices.macbook-pro]\nweight=0",
        "[fleet.devices.macbook-pro]\nweight=-1",
    ] {
        assert!(
            FactoryConfig::parse(BASE, Some(overlay)).is_err(),
            "{overlay}"
        );
    }
}

#[test]
fn host_groups_round_trip_through_catalog_and_local_overlay() {
    let config = FactoryConfig::parse(
        BASE,
        Some(
            "[factory.scheduling.host_groups]\ndesktop=2\n\
             [fleet.devices.windows-laptop]\nhost_group='desktop'\n\
             [fleet.devices.linux-workstation]\nhost_group='desktop'",
        ),
    )
    .unwrap();
    let catalog = config.catalog_toml().unwrap();
    let shared = FactoryConfig::parse(&catalog, None).unwrap();
    assert_eq!(shared.factory.scheduling.host_groups["desktop"].get(), 2);
    for id in ["windows-laptop", "linux-workstation"] {
        assert_eq!(
            shared.fleet.devices[id].host_group.as_deref(),
            Some("desktop")
        );
    }
    assert_eq!(shared.fleet.devices["macbook-pro"].host_group, None);
    let local = FactoryConfig::parse(
        &catalog,
        Some("[factory.scheduling.host_groups]\ndesktop=1"),
    )
    .unwrap();
    assert_eq!(local.factory.scheduling.host_groups["desktop"].get(), 1);
    assert_eq!(
        local.fleet.devices["windows-laptop"].host_group.as_deref(),
        Some("desktop")
    );

    for overlay in [
        "[fleet.devices.windows-laptop]\nhost_group=''",
        "[fleet.devices.windows-laptop]\nhost_group=' desktop'",
        "[fleet.devices.windows-laptop]\nhost_group=3",
        "[factory.scheduling.host_groups]\ndesktop=0",
        "[factory.scheduling.host_groups]\ndesktop=-1",
        "[factory.scheduling.host_groups]\n'bad/name'=2",
    ] {
        assert!(
            FactoryConfig::parse(BASE, Some(overlay)).is_err(),
            "{overlay}"
        );
    }
}

#[test]
fn provider_account_overrides_keep_order_and_stay_off_the_catalog() {
    let base = format!(
        "{BASE}\n[accounts.codex]\nentries = [{{id = 'pro', kind = 'oauth', profile = 'profile-pro'}}]"
    );
    let local = r#"
        [accounts.codex]
        strategy = "round_robin"
        cooldown_sec = 45
        entries = [
            {id = "plus", kind = "oauth", profile = "profile-plus"},
            {id = "api", kind = "api_key", key_env = "OPENAI_API_KEY_BACKUP"},
        ]
        [accounts.claude]
        entries = [{id = "host", kind = "api_key"}]
    "#;
    let root = tempdir().unwrap();
    let config = FactoryConfig::parse_at(root.path(), &base, Some(local)).unwrap();
    let pool = &config.accounts[&AgentCli::Codex];
    assert_eq!(pool.strategy, AccountStrategy::RoundRobin);
    assert_eq!(pool.cooldown_sec, 45);
    assert_eq!(
        pool.entries
            .iter()
            .map(ProviderAccount::id)
            .collect::<Vec<_>>(),
        ["plus", "api"]
    );
    assert!(
        matches!(&pool.entries[0], ProviderAccount::OAuth { profile, .. } if *profile == root.path().join("profile-plus"))
    );
    let catalog = config.catalog_toml().unwrap();
    assert!(
        FactoryConfig::parse(&catalog, None)
            .unwrap()
            .accounts
            .is_empty()
    );
    assert!(!catalog.contains("profile-plus") && !catalog.contains("OPENAI_API_KEY_BACKUP"));
    assert!(
        FactoryConfig::parse(
            &base,
            Some(&local.replace("OPENAI_API_KEY_BACKUP", "ANTHROPIC_API_KEY"))
        )
        .is_err()
    );
    assert!(
        FactoryConfig::parse(&base, Some(&local.replace("id = \"api\"", "id = \"plus\""))).is_err()
    );
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn resolves_explicit_registered_nested_worktree_and_remote() {
    let root = tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let factory = root.join("factory");
    let wt = factory.join("worktrees/example-app/attempt");
    let other = root.join("other");
    fs::create_dir_all(wt.join("src")).unwrap();
    fs::create_dir_all(&other).unwrap();
    let overlay = r#"
[repos.example-app]
path = "example-app"
host = "github"
public = false
default_branch = "main"
build_class = "light"
required_tags = []
risk_tier = "t1"
ui_globs = []
security_globs = []
remote_pattern = "example/app"
[repos.example-svc]
path = "example-svc"
host = "github"
public = false
default_branch = "main"
build_class = "light"
required_tags = []
risk_tier = "t1"
ui_globs = []
security_globs = []
remote_pattern = "example/svc"
"#;
    let mut cfg = FactoryConfig::parse(BASE, Some(overlay)).unwrap();
    cfg.repos.get_mut("factory").unwrap().path = factory.clone();
    git(&factory, &["init", "-q"]);
    git(&other, &["init", "-q"]);
    git(
        &other,
        &[
            "remote",
            "add",
            "origin",
            "git@example.test:example/app.git",
        ],
    );
    assert_eq!(
        resolve_target(&cfg, Some("EXAMPLE-APP"), &other, &factory)
            .unwrap()
            .name,
        "example-app"
    );
    assert!(matches!(
        resolve_target(&cfg, Some("missing"), &other, &factory),
        Err(TargetError::Unknown(_))
    ));
    assert_eq!(
        resolve_target(&cfg, None, &factory, &factory)
            .unwrap()
            .repo_dir,
        factory
    );
    assert_eq!(
        resolve_target(&cfg, None, &wt.join("src"), &factory)
            .unwrap()
            .repo_dir,
        wt
    );
    assert_eq!(
        resolve_target(&cfg, None, &other, &factory).unwrap().name,
        "example-app"
    );
    git(
        &other,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.test/example/app-extended.git",
        ],
    );
    assert!(matches!(
        resolve_target(&cfg, None, &other, &factory),
        Err(TargetError::Missing(_))
    ));
    git(
        &other,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.test/example/svc.git",
        ],
    );
    cfg.repos.get_mut("example-app").unwrap().remote_pattern = Some("example/svc".into());
    assert!(matches!(
        resolve_target(&cfg, None, &other, &factory),
        Err(TargetError::Ambiguous(_))
    ));
}

#[test]
fn config_paths_resolve_to_canonical_git_root_from_nested_dir() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join("a/b")).unwrap();
    let mut cfg = FactoryConfig::parse(BASE, None).unwrap();
    cfg.repos.get_mut("factory").unwrap().path = repo.join("a/..");
    git(&repo, &["init", "-q"]);
    let target = resolve_target(&cfg, None, &repo.join("a/b"), dir.path()).unwrap();
    assert_eq!(target.name, "factory");
    assert_eq!(target.repo_dir, repo.canonicalize().unwrap());
}

#[test]
fn every_plan_has_expected_dependencies_and_one_final_landing_step() {
    use BlueprintStep::*;
    let plans: &[(BlueprintKind, &[BlueprintStep])] = &[
        (
            BlueprintKind::Bugfix,
            &[
                Hydrate,
                Repro,
                Implement,
                Verify,
                Holdout,
                Seal,
                Review,
                CommitDraftPr,
            ],
        ),
        (
            BlueprintKind::Feature,
            &[
                Hydrate,
                Implement,
                Verify,
                Holdout,
                Seal,
                Review,
                CommitDraftPr,
            ],
        ),
        (
            BlueprintKind::Security,
            &[
                Hydrate,
                SecurityRegression,
                Patch,
                Verify,
                Holdout,
                Seal,
                Review,
                CommitDraftPr,
            ],
        ),
        (
            BlueprintKind::Gc,
            &[
                Hydrate,
                DriftScan,
                MinimalFix,
                Verify,
                Seal,
                Review,
                CommitDraftPr,
            ],
        ),
        (
            BlueprintKind::Compact,
            &[
                AnalyzeRecurringFindings,
                GenerateLinterRule,
                Verify,
                Seal,
                Review,
                CommitDraftPr,
            ],
        ),
    ];
    for &(kind, expected) in plans {
        assert_eq!(BlueprintPlan::new(kind).steps, expected);
    }
    assert!(!RunOptions::default().draft_pr);
    assert!(!RunOptions::default().unsafe_no_sandbox);
}

#[test]
fn strict_review_accepts_direct_and_cli_envelopes_and_promotes_block() {
    let payload = json!({"verdict":"PASS","summary":"reviewed","findings":[{"severity":"BLOCK","file":"a.rs","line":0,"title":"bad","detail":"details"}]});
    for value in [
        payload.clone(),
        json!({"type":"result","is_error":false,"structured_output":payload}),
        json!({"is_error":false,"result":payload.to_string()}),
    ] {
        assert_eq!(
            parse_structured_review(&value.to_string()).unwrap().verdict,
            ReviewVerdict::Block
        );
    }
    let schema: serde_json::Value = serde_json::from_str(REVIEW_OUTPUT_SCHEMA_JSON).unwrap();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["findings"]["items"]["required"],
        json!(["severity", "file", "line", "title", "detail"])
    );
}

#[test]
fn structured_review_rejects_text_errors_and_schema_violations() {
    let good = json!({"verdict":"PASS","summary":"ok","findings":[]});
    assert_eq!(
        parse_structured_review(&good.to_string()).unwrap().verdict,
        ReviewVerdict::Pass
    );
    for bad in [
        json!("PASS"),
        json!({"result":"Verdict: PASS"}),
        json!({"verdict":"PASS","findings":[]}),
        json!({"is_error":true,"structured_output":good}),
        json!({"is_error":"false","result":good.to_string()}),
        json!({"verdict":"PASS","summary":"","findings":[],"extra":false}),
        json!({"verdict":"OK","summary":"ok","findings":[]}),
    ] {
        assert!(parse_structured_review(&bad.to_string()).is_err(), "{bad}");
    }
    for finding in [
        json!({"severity":"NIT","file":"","line":-1,"title":"","detail":""}),
        json!({"severity":"NIT","file":"","line":0,"title":""}),
        json!({"severity":"NIT","file":"","line":0,"title":"","detail":"","other":null}),
    ] {
        assert!(
            parse_structured_review(
                &json!({"verdict":"PASS","summary":"","findings":[finding]}).to_string()
            )
            .is_err()
        );
    }
    assert!(
        parse_structured_review(
            r#"{"verdict":"BLOCK","verdict":"PASS","summary":"","findings":[]}"#
        )
        .is_err()
    );
}

#[test]
fn duration_and_glob_boundaries() {
    for (s, n) in [
        ("2h", 7200),
        (" 5M ", 300),
        ("9", 9),
        ("1s", 1),
        ("0", 42),
        ("2z", 42),
        ("-1", 42),
        ("90h", 86400),
        ("9999999999999999999999999", 86400),
    ] {
        assert_eq!(parse_duration_secs(s, 42), n);
    }
    let glob = compile_globs(["src/*.rs", "ui/**"]).unwrap();
    assert!(glob.is_match("src/a.rs"));
    assert!(glob.is_match("ui/path/a.html"));
    assert!(!glob.is_match("src/sub/a.rs"));
    assert!(!glob.is_match("ui2/a.html"));
}

#[test]
fn feature_maps_read_both_formats_and_validate_globs() {
    let dir = tempdir().unwrap();
    let json = dir.path().join("feature-map.json");
    let toml = dir.path().join("feature-map.toml");
    fs::write(
        &json,
        r#"{"flows":[{"name":"signup","paths":["src/**"],"checks":["signup-ui"]}]}"#,
    )
    .unwrap();
    fs::write(
        &toml,
        "[[flows]]\nname='signup'\npaths=['src/**']\nchecks=['signup-ui']\n",
    )
    .unwrap();
    assert_eq!(
        FeatureMap::load(&json).unwrap(),
        FeatureMap::load(&toml).unwrap()
    );
    fs::write(&toml, "[[flows]]\nname='invalid'\npaths=['[']\nchecks=[]").unwrap();
    assert!(FeatureMap::load(&toml).is_err());
}

#[test]
fn fingerprint_and_score_are_scoped_and_stable() {
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let mut event = IntakeEvent {
        repo: "demo".into(),
        source: IntakeSourceKind::Gitlab,
        external_id: Some("42".into()),
        title: "title".into(),
        detail: "detail".into(),
        affected_path: Some("a.rs".into()),
    };
    let before = event.fingerprint();
    assert_eq!(event.actionability_score(), 100);
    event.title = "updated".into();
    assert_eq!(event.fingerprint(), before);
    event.repo = "other".into();
    assert_ne!(event.fingerprint(), before);
    event.external_id = None;
    assert_eq!(event.actionability_score(), 85);
    let fallback = event.fingerprint();
    event.title = "different".into();
    assert_ne!(event.fingerprint(), fallback);
}

#[test]
fn budget_stops_at_cap_and_fails_closed_on_bad_accounting() {
    let b = BudgetPolicy {
        max_budget_usd: Some(1.0),
    };
    assert!(b.allows_turn(0.99));
    for spent in [1.0, 2.0, -0.1, f64::NAN, f64::INFINITY] {
        assert!(!b.allows_turn(spent));
    }
    assert!(
        !BudgetPolicy {
            max_budget_usd: Some(f64::NAN)
        }
        .allows_turn(0.0)
    );
    assert!(BudgetPolicy::default().allows_turn(1e3));
}

#[test]
fn expand_home_is_component_scoped() {
    assert_eq!(
        expand_home(Path::new("~/repos")),
        std::env::home_dir().unwrap().join("repos")
    );
    assert_eq!(
        expand_home(Path::new("~user/repos")),
        Path::new("~user/repos")
    );
}

#[test]
fn sandbox_requires_an_explicit_opt_out() {
    assert_eq!(
        SandboxMode::Strict.for_run(false).unwrap(),
        SandboxMode::Strict
    );
    assert!(SandboxMode::Disabled.for_run(false).is_err());
    for mode in [SandboxMode::Strict, SandboxMode::Disabled] {
        assert_eq!(mode.for_run(true).unwrap(), SandboxMode::Disabled);
    }
}

#[test]
fn strict_review_does_not_hide_invalid_fields_behind_envelope() {
    let inner = json!({"verdict":"PASS","summary":"ok","findings":[]});
    let ambiguous = json!({"verdict":"BLOCK","result":inner.to_string()});
    assert!(parse_structured_review(&ambiguous.to_string()).is_err());
}
