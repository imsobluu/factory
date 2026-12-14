use super::*;
use crate::git::git;
use factory_core::{AgentCli, FactoryConfig, RepoConfig, ReviewRole, Uuid};
#[cfg(unix)]
use std::time::Duration;
use std::{fs, path::Path};
use tempfile::TempDir;

fn config() -> FactoryConfig {
    FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap()
}
fn repo_config(path: &Path) -> RepoConfig {
    let mut repo = config().repos.remove("factory").unwrap();
    repo.path = path.into();
    repo.remote_pattern = None;
    repo
}
fn write(path: &Path, file: &str, content: impl AsRef<[u8]>) {
    let file = path.join(file);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}
fn snapshot(p: &Path) {
    git(p, &["add", "-A"]).unwrap();
    git(
        p,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"],
    )
    .unwrap();
}
fn repository() -> TempDir {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-qb", "main"]).unwrap();
    git(d.path(), &["config", "user.email", "test@example.com"]).unwrap();
    git(d.path(), &["config", "user.name", "test"]).unwrap();
    write(d.path(), "tracked", "base\n");
    snapshot(d.path());
    d
}
#[test]
fn sealed_tree_preserves_partial_staging_and_tracks_mutations() {
    let d = repository();
    let p = d.path();
    let base = git(p, &["rev-parse", "HEAD^{tree}"]).unwrap();
    assert_eq!(compute_worktree_tree_sha(p).unwrap(), base);
    write(p, "tracked", "staged");
    git(p, &["add", "tracked"]).unwrap();
    let index = p.join(git(p, &["rev-parse", "--git-path", "index"]).unwrap());
    let staged = fs::read(&index).unwrap();
    write(p, "tracked", "working");
    write(p, "new", "new");
    let sha = compute_worktree_tree_sha(p).unwrap();
    assert_ne!(base, sha);
    assert_eq!(staged, fs::read(&index).unwrap());
    assert_eq!(
        git(p, &["show", &format!("{sha}:tracked")]).unwrap(),
        "working"
    );
    write(p, "new", "second");
    let next = compute_worktree_tree_sha(p).unwrap();
    assert_ne!(sha, next);
    git(p, &["add", "-A"]).unwrap();
    assert_eq!(git(p, &["write-tree"]).unwrap(), next);
}
#[test]
fn linked_worktree_fetch_pin_metadata_and_clean_removal() {
    let d = repository();
    let p = d.path();
    git(p, &["remote", "add", "origin", p.to_str().unwrap()]).unwrap();
    let root = tempfile::tempdir().unwrap();
    let cfg = repo_config(p);
    let id = Uuid::new_v4();
    let m = create_worktree(root.path(), "repo", &cfg, id, "../Bad task?", "factory").unwrap();
    assert_eq!(m.base_sha, git(p, &["rev-parse", "HEAD"]).unwrap());
    assert!(m.branch.starts_with("factory/bad-task-"));
    write(&m.worktree_dir, "tracked", "linked");
    assert_ne!(
        compute_worktree_tree_sha(&m.worktree_dir).unwrap(),
        compute_worktree_tree_sha(p).unwrap()
    );
    let trees = list_worktrees(root.path(), Some("repo")).unwrap();
    assert!(trees[0].dirty);
    assert!(remove_worktree(&trees[0], false, true).is_err());
    git(&m.worktree_dir, &["restore", "tracked"]).unwrap();
    remove_worktree(&m, false, true).unwrap();
    assert!(list_worktrees(root.path(), None).unwrap().is_empty());
    assert!(create_worktree(root.path(), "../repo", &cfg, id, "x", "factory").is_err());
}
#[test]
fn discovery_cleanup_uses_the_fetched_base_and_preserves_new_work() {
    let upstream = repository();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    git(
        root.path(),
        &["clone", "-q", upstream.path().to_str().unwrap(), "repo"],
    )
    .unwrap();
    let original = resolve_commit(&repo, "HEAD").unwrap();
    write(upstream.path(), "tracked", "next");
    snapshot(upstream.path());
    let create = || {
        create_worktree(
            root.path(),
            "qa-test",
            &repo_config(&repo),
            Uuid::new_v4(),
            "discovery",
            "qa",
        )
        .unwrap()
    };
    let meta = create();
    assert_ne!(meta.base_sha, original);
    remove_discovery_worktree(&meta).unwrap();
    assert!(resolve_commit(&repo, &meta.branch).is_err());
    assert_eq!(resolve_commit(&repo, "HEAD").unwrap(), original);
    assert!(!meta.meta_path.exists());
    let changed = create();
    write(&changed.worktree_dir, "tracked", "keep");
    assert!(remove_discovery_worktree(&changed).is_err());
    git(&repo, &["config", "user.email", "test@example.com"]).unwrap();
    git(&repo, &["config", "user.name", "test"]).unwrap();
    snapshot(&changed.worktree_dir);
    assert!(remove_discovery_worktree(&changed).is_err());
    assert!(changed.worktree_dir.exists() && changed.meta_path.exists());
    assert_ne!(
        resolve_commit(&repo, &changed.branch).unwrap(),
        changed.base_sha
    );
}

#[test]
fn workers_clone_missing_or_empty_repo_and_share_it_across_runs() {
    let source = repository();
    let root = tempfile::tempdir().unwrap();
    let bare = root.path().join("upstream.git");
    git(
        source.path(),
        &["clone", "--bare", "--", ".", bare.to_str().unwrap()],
    )
    .unwrap();
    let head = git(source.path(), &["rev-parse", "HEAD"]).unwrap();
    for empty in [false, true] {
        let path = root.path().join(format!("repos/{empty}"));
        if empty {
            fs::create_dir_all(&path).unwrap();
        }
        let mut cfg = repo_config(&path);
        // The fixture constructs RepoConfig directly so all Git traffic stays on disk.
        cfg.remote_url = Some(bare.to_str().unwrap().into());
        cfg.remote = Some("upstream".into());
        let start = std::sync::Barrier::new(2);
        let trees = root.path().join("trees");
        let run = || {
            start.wait();
            create_worktree(&trees, "repo", &cfg, Uuid::new_v4(), "clone", "factory").unwrap()
        };
        std::thread::scope(|threads| {
            let other = threads.spawn(run);
            for worktree in [run(), other.join().unwrap()] {
                assert_eq!(worktree.base_sha, head);
                assert_eq!(
                    fs::read_to_string(worktree.worktree_dir.join("tracked")).unwrap(),
                    "base\n"
                );
            }
        });
        assert_eq!(git(&path, &["remote"]).unwrap(), "upstream");
    }
}

#[test]
fn missing_clone_source_leaves_destination_untouched() {
    let root = tempfile::tempdir().unwrap();
    let repo = repo_config(&root.path().join("missing"));
    let err = create_worktree(
        root.path(),
        "repo",
        &repo,
        Uuid::new_v4(),
        "clone",
        "factory",
    )
    .unwrap_err();
    assert!(err.to_string().contains("no remote_url is configured"));
    assert!(!repo.path.exists());
}

#[test]
fn failed_clone_cleans_up_without_publishing_a_partial_checkout() {
    let root = tempfile::tempdir().unwrap();
    let mut repo = repo_config(&root.path().join("repos/fixture"));
    repo.remote_url = Some(root.path().join("absent.git").to_str().unwrap().into());
    let err = create_worktree(
        root.path(),
        "repo",
        &repo,
        Uuid::new_v4(),
        "clone",
        "factory",
    )
    .unwrap_err();
    assert!(err.to_string().contains("git clone failed"));
    assert_eq!(fs::read_dir(root.path().join("repos")).unwrap().count(), 0);
}

#[test]
fn a_populated_destination_cannot_resolve_to_its_parent_repository() {
    let root = repository();
    let path = root.path().join("repos/fixture");
    write(&path, "keep", "local data");
    let cfg = repo_config(&path);
    let error = create_worktree(
        root.path(),
        "repo",
        &cfg,
        Uuid::new_v4(),
        "clone",
        "factory",
    )
    .unwrap_err();
    assert!(error.to_string().contains("nonempty"));
    assert_eq!(fs::read_to_string(path.join("keep")).unwrap(), "local data");
}

#[test]
fn diff_uses_configured_remote_and_preserves_unusual_names() {
    let d = repository();
    let p = d.path();
    git(p, &["update-ref", "refs/remotes/upstream/main", "HEAD"]).unwrap();
    write(p, "tracked", "next");
    snapshot(p);
    git(p, &["update-ref", "refs/remotes/origin/main", "HEAD"]).unwrap();
    let unusual = if cfg!(windows) {
        "line break # é"
    } else {
        "line\nbreak"
    };
    write(p, unusual, "visible");
    write(p, "binary", [0, 65]);
    write(p, "large", "hidden".repeat(8000));
    #[cfg(unix)]
    std::os::unix::fs::symlink(p.join("large"), p.join("linked")).unwrap();
    let ctx = collect_diff_context(p, None, "main", "upstream").unwrap();
    assert_eq!(ctx.base_ref, "upstream/main");
    assert!(
        ctx.changed_files.contains(&unusual.into())
            && ctx.changed_files.contains(&"tracked".into())
    );
    assert!(ctx.diff_excerpt.contains("visible") && !ctx.diff_excerpt.contains("hidden"));
    assert!(collect_diff_context(p, Some("--invalid"), "main", "origin").is_err());
    write(p, "tracked", "ç".repeat(30000));
    let ctx = collect_diff_context(p, Some("HEAD"), "main", "origin").unwrap();
    assert!(ctx.diff_excerpt.ends_with("[diff truncated]"));
    assert_eq!(ctx.diff_excerpt.chars().count(), 28000);
}
#[test]
fn tamper_protects_configs_and_existing_scripts_across_packages() {
    let d = repository();
    let p = d.path();
    let pkg = r#"{"scripts":{"test":"real","lint":"check","typecheck":"tsc","build":"build"}}"#;
    for f in [
        "package.json",
        "frontend/package.json",
        "web/package.json",
        "review-ui/package.json",
    ] {
        write(p, f, pkg);
    }
    write(p, "tsconfig.json", "{}");
    snapshot(p);
    write(
        p,
        "frontend/package.json",
        pkg.replace(
            "{\"scripts\"",
            "{\"dependencies\":{\"lib\":\"2\"},\"scripts\"",
        ),
    );
    assert!(check_config_tamper(p, "HEAD", false).unwrap().ok);
    write(p, "tsconfig.json", "changed");
    write(p, "scripts/verify.sh", "exit 0");
    write(p, "web/package.json", pkg.replace("real", "easy"));
    fs::remove_file(p.join("review-ui/package.json")).unwrap();
    let report = check_config_tamper(p, "HEAD", false).unwrap();
    assert_eq!(
        report.violations,
        [
            "scripts/verify.sh",
            "tsconfig.json",
            "web/package.json",
            "review-ui/package.json"
        ]
    );
    assert!(check_config_tamper(p, "HEAD", true).unwrap().ok);
    git(p, &["restore", "."]).unwrap();
    snapshot(p);
    write(p, "scripts/verify.sh", "weakened");
    assert!(!check_config_tamper(p, "HEAD", false).unwrap().ok);
    fs::remove_file(p.join("scripts/verify.sh")).unwrap();
    assert!(!check_config_tamper(p, "HEAD", false).unwrap().ok);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(p.join("tracked"), p.join("scripts/verify.sh")).unwrap();
        assert!(!check_config_tamper(p, "HEAD", false).unwrap().ok);
    }
}
#[test]
fn protects_agent_configuration_and_added_lifecycle_scripts() {
    let d = repository();
    let p = d.path();
    write(p, ".gitignore", ".claude/local/\n");
    write(p, ".claude/settings.json", "{}");
    write(p, ".codex/config.toml", "original");
    write(p, "package.json", r#"{"scripts":{"lint":"check"}}"#);
    snapshot(p);
    assert!(check_config_tamper(p, "HEAD", false).unwrap().ok);
    write(p, ".claude/settings.json", r#"{"hooks":{}}"#);
    fs::remove_file(p.join(".codex/config.toml")).unwrap();
    write(p, ".mcp.json", "{}");
    write(
        p,
        "package.json",
        r#"{"scripts":{"pretest":"fixture","lint":"check"}}"#,
    );
    write(p, "web/package.json", r#"{"scripts":{"build":"fixture"}}"#);
    assert_eq!(
        check_config_tamper(p, "HEAD", false).unwrap().violations,
        [
            ".mcp.json",
            ".claude",
            ".codex",
            "package.json",
            "web/package.json"
        ]
    );
    assert!(check_config_tamper(p, "HEAD", true).unwrap().ok);
    git(p, &["restore", "."]).unwrap();
    write(p, ".claude/local/settings.json", "{}");
    assert!(
        check_config_tamper(p, "HEAD", false)
            .unwrap()
            .violations
            .contains(&".claude".into())
    );
    #[cfg(unix)]
    {
        fs::remove_dir_all(p.join(".claude")).unwrap();
        std::os::unix::fs::symlink(p.join(".codex"), p.join(".claude")).unwrap();
        assert!(
            check_config_tamper(p, "HEAD", false)
                .unwrap()
                .violations
                .contains(&".claude".into())
        );
    }
}

#[test]
fn scanner_blocks_artifacts_and_untrusted_ignores() {
    let d = repository();
    let p = d.path();
    let o = SecretScanOptions::default();
    for f in [
        ".env.production",
        ".env",
        "keys/dev.KEY",
        "data.sqlite",
        "service.log",
        "cache.db-shm",
        "cert.mobileprovision",
        ".env.example",
        ".env.sample",
        ".env.template",
    ] {
        write(p, f, "test");
    }
    git(p, &["add", "data.sqlite"]).unwrap();
    let scan = scan_repo_secrets(p, &o, None).unwrap();
    assert!(!scan.ok);
    assert_eq!(scan.findings.len(), 7);
    git(p, &["restore", "--staged", "."]).unwrap();
    git(p, &["clean", "-fd"]).unwrap();
    write(p, ".gitleaksignore", "new");
    assert_eq!(
        scan_repo_secrets(p, &o, None).unwrap().findings[0].rule,
        "untrusted-ignore-policy"
    );
    git(p, &["add", ".gitleaksignore"]).unwrap();
    fs::remove_file(p.join(".gitleaksignore")).unwrap();
    assert!(!scan_repo_secrets(p, &o, None).unwrap().ok);
}
#[test]
fn scanner_redacts_leaks_and_caches_only_clean_history() {
    let d = repository();
    let p = d.path();
    let policy = tempfile::tempdir().unwrap();
    let cfg = policy.path().join("rules.toml");
    fs::write(&cfg,"title='fixture'\n[[rules]]\nid='fixture'\ndescription='fixture'\nregex='MARKER_[0-9]{12}'\n").unwrap();
    let store = factory_store::SqliteStore::open(policy.path().join("cache.sqlite")).unwrap();
    let opts = SecretScanOptions {
        config: Some(cfg),
        ..Default::default()
    };
    assert!(scan_repo_secrets(p, &opts, Some(&store)).unwrap().ok);
    write(p, "fresh", "MARKER_123456789012");
    let scan = scan_repo_secrets(p, &opts, Some(&store)).unwrap();
    assert!(!scan.ok && scan.history_cached);
    assert!(!serde_json::to_string(&scan).unwrap().contains("MARKER"));
    let staged = SecretScanOptions {
        staged_only: true,
        ..opts.clone()
    };
    assert!(scan_repo_secrets(p, &staged, None).unwrap().ok);
    git(p, &["add", "fresh"]).unwrap();
    assert!(!scan_repo_secrets(p, &staged, None).unwrap().ok);
    snapshot(p);
    let history = SecretScanOptions {
        history_only: true,
        ..opts
    };
    for _ in 0..2 {
        let s = scan_repo_secrets(p, &history, Some(&store)).unwrap();
        assert!(!s.history_cached && !s.ok);
    }
}
#[cfg(unix)]
#[tokio::test]
async fn holdout_protocol_isolates_symptoms_and_evidence() {
    let repo = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let root = external.path();
    let script = root.join("project/run.sh");
    write(repo.path(), "project/run.sh", "exit 0");
    assert!(resolve_holdout_script(&[repo.path().into()], "project", repo.path()).is_none());
    for (i, (exit, label)) in [
        (0, "PASS"),
        (77, "SKIPPED"),
        (3, "INFRA_ERROR"),
        (1, "FAIL"),
    ]
    .into_iter()
    .enumerate()
    {
        write(
            root,
            "project/run.sh",
            format!(
                "test -n \"$FACTORY_ROOT\" && test \"$FACTORY_REPO_DIR\" = \"$PWD\" && test \"$FACTORY_PORT_BASE\" = 9080 && test \"$FACTORY_REPO_NAME\" = project || exit 22\necho 'raw internal trace' >&2\nprintf symptom > \"$FACTORY_SYMPTOM_FILE\"\nprintf 'abc' > \"$FACTORY_EVIDENCE_DIR/test.log\"\nln -s \"$0\" \"$FACTORY_EVIDENCE_DIR/leak.txt\"\nexit {exit}\n"
            ),
        );
        let evidence = root.join(format!("evidence-{i}"));
        let r = run_holdout(&HoldoutRunOptions {
            sandbox: None,
            sandbox_mode: factory_core::SandboxMode::Disabled,
            script: &script,
            repo_name: "project",
            repo_dir: repo.path(),
            factory_root: root,
            evidence_dir: &evidence,
            port_base: 9080,
            timeout: Duration::from_secs(5),
        })
        .await
        .unwrap();
        assert_eq!(r.status, label);
        assert_eq!(r.skipped, exit == 77);
        assert_eq!(r.ok, exit == 0 || exit == 77);
        assert_eq!(r.infra_error, exit == 3);
        assert_eq!(r.symptom_summary.as_deref(), (!r.ok).then_some("symptom"));
        assert_eq!(r.evidence.len(), 1);
        assert_eq!(r.evidence[0].bytes, 3);
        assert_eq!(r.evidence[0].item.sha256, factory_core::sha256(b"abc"));
    }
    assert_eq!(
        resolve_holdout_script(&[root.into()], "project", repo.path()),
        Some(script.canonicalize().unwrap())
    );
    write(
        root,
        "project/run.sh",
        "echo \"$0 failed check\" >&2\nexit 1",
    );
    let evidence = root.join("fallback");
    let opts = HoldoutRunOptions {
        sandbox: None,
        sandbox_mode: factory_core::SandboxMode::Disabled,
        script: &script,
        repo_name: "project",
        repo_dir: repo.path(),
        factory_root: root,
        evidence_dir: &evidence,
        port_base: 1,
        timeout: Duration::from_secs(5),
    };
    let strict = HoldoutRunOptions {
        sandbox_mode: factory_core::SandboxMode::Strict,
        ..opts
    };
    assert!(matches!(
        run_holdout(&strict).await,
        Err(VerifyError::Invalid(_))
    ));
    let r = run_holdout(&opts).await.unwrap();
    assert_eq!(
        r.symptom_summary.as_deref(),
        Some("External holdout failed.")
    );
    write(
        root,
        "project/run.sh",
        "echo private >&2\nln -s \"$0\" \"$FACTORY_SYMPTOM_FILE\"\nexit 1",
    );
    assert_eq!(
        run_holdout(&opts).await.unwrap().symptom_summary.as_deref(),
        Some("Invalid holdout symptom file")
    );
}
#[test]
fn reviewer_selection_and_cli_routing() {
    let cfg = config();
    let repo = &cfg.repos["factory"];
    let roles = |files: &[&str], full, ui, no_ui| {
        select_reviewers(
            repo,
            &files.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            full,
            ui,
            no_ui,
        )
        .into_iter()
        .map(|p| p.role)
        .collect::<Vec<_>>()
    };
    use ReviewRole::*;
    assert_eq!(roles(&["readme"], false, false, false), [Change]);
    assert_eq!(
        roles(&["apps/web/x", "scripts/v"], false, false, false),
        [Change, Security, Qa, Design]
    );
    assert_eq!(roles(&[], true, true, true), [Change, Security]);
    assert_eq!(roles(&[], false, true, false), [Change, Qa, Design]);
    let role = &cfg.review.roles[&Change];
    assert_eq!(
        resolve_reviewer_cli(role, &cfg.review, None, Some(AgentCli::Codex), true, true),
        "claude"
    );
    assert_eq!(
        resolve_reviewer_cli(role, &cfg.review, None, Some(AgentCli::Claude), true, true),
        "codex"
    );
    assert_eq!(
        resolve_reviewer_cli(role, &cfg.review, None, Some(AgentCli::Codex), true, false),
        "codex"
    );
    assert_eq!(
        resolve_reviewer_cli(
            role,
            &cfg.review,
            Some(AgentCli::Codex),
            Some(AgentCli::Codex),
            true,
            true
        ),
        "codex"
    );
}
#[test]
fn evidence_images_require_regular_contained_files() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    write(p, "ok.JPG", "image");
    write(p, "other.txt", "text");
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "other.png", "out");
    let paths = [
        p.join("ok.JPG"),
        p.join("other.txt"),
        outside.path().join("other.png"),
    ];
    #[cfg(unix)]
    let paths = {
        std::os::unix::fs::symlink(p.join("ok.JPG"), p.join("link.jpg")).unwrap();
        std::os::unix::fs::symlink(outside.path(), p.join("linkdir")).unwrap();
        [
            paths.as_slice(),
            &[p.join("link.jpg"), p.join("linkdir/other.png")],
        ]
        .concat()
    };
    assert_eq!(
        filter_safe_evidence_images(&paths, p),
        [p.join("ok.JPG").canonicalize().unwrap()]
    );
}
#[test]
fn init_dry_run_write_repeat_and_force() {
    let d = repository();
    let p = d.path();
    let outside = tempfile::tempdir().unwrap();
    let root = outside.path().join("holdouts");
    let cfg = repo_config(p);
    write(p, "package.json", r#"{"scripts":{"test":"echo safe"}}"#);
    let r = init_repo_factory("repo", &cfg, &root, true, false).unwrap();
    assert_eq!(r.targets.len(), 3);
    assert!(!root.exists());
    assert!(!p.join("scripts").exists());
    init_repo_factory("repo", &cfg, &root, false, false).unwrap();
    assert!(factory_core::FeatureMap::load(&p.join("feature-map.json")).is_ok());
    assert!(
        fs::read_to_string(p.join("scripts/verify.sh"))
            .unwrap()
            .contains("'npm' 'run' 'test'")
    );
    write(p, "scripts/verify.sh", "custom");
    assert_eq!(
        init_repo_factory("repo", &cfg, &root, false, false)
            .unwrap()
            .skipped
            .len(),
        3
    );
    assert_eq!(
        fs::read_to_string(p.join("scripts/verify.sh")).unwrap(),
        "custom"
    );
    init_repo_factory("repo", &cfg, &root, false, true).unwrap();
    assert_ne!(
        fs::read_to_string(p.join("scripts/verify.sh")).unwrap(),
        "custom"
    );
    assert!(init_repo_factory("repo", &cfg, &p.join("private"), true, false).is_err());
    assert!(init_repo_factory("../repo", &cfg, &root, false, true).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(p.join("scripts/verify.sh")).unwrap();
        std::os::unix::fs::symlink(p.join("tracked"), p.join("scripts/verify.sh")).unwrap();
        assert!(init_repo_factory("repo", &cfg, &root, false, true).is_err());
    }
}
#[tokio::test]
async fn stacks_fail_closed_and_select_expected_tools() {
    let d = repository();
    let p = d.path();
    assert!(
        !run_stack_checks(p, &Default::default(), None)
            .await
            .unwrap()
            .ok
    );
    write(p, "scripts/verify.sh", "exit 5");
    let check = run_stack_checks(p, &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(check.steps[0].summary.exit_code, Some(5));
    assert!(!check.ok);
    write(p, "Cargo.toml", "[workspace]\n");
    write(
        p,
        "frontend/package.json",
        r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1","lint":"lint","build":"make"}}"#,
    );
    write(p, "frontend/yarn.lock", "");
    write(p, "pytest.ini", "");
    write(p, "backend/pyproject.toml", "");
    let (steps, _) = crate::stacks::plan(p, true).unwrap();
    assert_eq!(steps.len(), 7);
    assert_eq!(steps[0].args, ["fmt", "--all", "--check"]);
    assert_eq!(
        steps[1].args,
        [
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings"
        ]
    );
    assert_eq!(steps[3].program, "yarn");
    assert_eq!(steps[3].args, ["run", "lint"]);
    assert_eq!(steps[4].args, ["run", "build"]);
    assert!(steps[5].dir.ends_with("backend"));
}

#[cfg(unix)]
fn fixture_cli(root: &Path, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    write(root, name, format!("#!/bin/sh\nset -eu\n{script}\n"));
    fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o755)).unwrap();
}

// Re-exec only this test so fake CLIs never affect another parallel test's PATH.
#[cfg(unix)]
#[test]
fn host_and_reviewer_cli_protocols() {
    use factory_core::{GitHost, ReviewVerdict, SandboxMode, SandboxNetwork, SandboxSpec};
    use std::{collections::BTreeMap, path::PathBuf};
    const VAR: &str = "FACTORY_VERIFY_TEST_BIN";
    let Some(bin) = std::env::var_os(VAR).map(PathBuf::from) else {
        let tmp = tempfile::tempdir().unwrap();
        let path = std::env::join_paths(
            std::iter::once(tmp.path().to_owned())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::host_and_reviewer_cli_protocols",
                "--nocapture",
            ])
            .env(VAR, tmp.path())
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    let d = repository();
    let p = d.path();
    let mut cfg = repo_config(p);
    git(p, &["remote", "add", "origin", p.to_str().unwrap()]).unwrap();
    let worktrees = bin.join("worktrees");
    for (host, program, request, pin) in [
        (GitHost::Github, "gh", "pr", "--match-head-commit"),
        (GitHost::Gitlab, "glab", "mr", "--sha"),
    ] {
        cfg.host = host;
        fixture_cli(&bin, if program == "gh" { "glab" } else { "gh" }, "exit 91");
        let m =
            create_worktree(&worktrees, "repo", &cfg, Uuid::new_v4(), "task", "factory").unwrap();
        let state = if host == GitHost::Github {
            serde_json::json!({"state":"OPEN","headRefOid":m.base_sha,"headRefName":m.branch,"isDraft":false,"isCrossRepository":false,"mergeable":"MERGEABLE","statusCheckRollup":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"}]})
        } else {
            serde_json::json!({"state":"opened","sha":m.base_sha,"source_branch":m.branch,"draft":false,"has_conflicts":false,"source_project_id":1,"target_project_id":1,"head_pipeline":{"sha":m.base_sha,"status":"success"}})
        };
        let issue = if host == GitHost::Github {
            serde_json::json!({"number":7,"url":"test","labels":[{"name":"bug"}],"title":"task","state":"OPEN"})
        } else {
            serde_json::json!({"iid":7,"web_url":"test","labels":["bug"],"title":"task","state":"opened"})
        };
        write(&bin, "issue", issue.to_string());
        write(&bin, "issues", serde_json::json!([issue]).to_string());
        let mut post = state.clone();
        let url = match host {
            GitHost::Github => "https://example.invalid/project/repo/pull/8",
            GitHost::Gitlab => "https://example.invalid/project/repo/-/merge_requests/8",
        };
        post[if host == GitHost::Github {
            "url"
        } else {
            "web_url"
        }] = url.into();
        post["state"] = if host == GitHost::Github {
            "MERGED".into()
        } else {
            "merged".into()
        };
        write(&bin, "before", state.to_string());
        write(&bin, "after", state.to_string());
        fixture_cli(
            &bin,
            program,
            &format!(
                r#"
cd "$FACTORY_VERIFY_TEST_BIN"
echo "$*" >> calls
case "$1 $2" in
  'issue list') cat issues ;;
  'issue view') cat issue ;;
  '{request} view') if test -f merged; then cat after; else cat before; fi ;;
  '{request} ready'|'{request} update') exit 0 ;;
  '{request} merge') case " $* " in *' {pin} {sha} '*) touch merged ;; *) exit 22 ;; esac ;;
  *) exit 99 ;;
esac"#,
                sha = m.base_sha
            ),
        );
        assert_eq!(list_issues(&cfg, Some("bug"), 12).unwrap()[0].number, 7);
        assert_eq!(fetch_issue(&cfg, 7).unwrap().labels, ["bug"]);
        let mut opts = LandOptions {
            repo_name: "repo",
            repo_config: &cfg,
            number: 8,
            worktrees_root: &worktrees,
            strategy: MergeStrategy::Squash,
            ready: false,
            skip_checks: false,
            dry_run: true,
            keep_branch: false,
        };
        assert!(land_pull_request(&opts).unwrap().ok);
        assert!(!bin.join("merged").exists());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let is_merged = |sha: &str| {
            rt.block_on(published_request_merged(&cfg, url, &m.branch, sha))
                .unwrap()
        };
        assert!(!is_merged(&m.base_sha));
        fs::write(bin.join("merged"), "").unwrap();
        write(&bin, "after", post.to_string());
        assert!(is_merged(&m.base_sha));
        assert!(!is_merged("other head"));
        fs::remove_file(bin.join("merged")).unwrap();
        write(&bin, "after", state.to_string());
        let (sha_field, draft_field, conflict_field, ci_field) = match host {
            GitHost::Github => ("headRefOid", "isDraft", "mergeable", "statusCheckRollup"),
            GitHost::Gitlab => ("sha", "draft", "has_conflicts", "head_pipeline"),
        };
        for (key, value) in [
            (sha_field, serde_json::Value::Null),
            (draft_field, true.into()),
            (conflict_field, serde_json::Value::Null),
            (ci_field, serde_json::Value::Null),
        ] {
            let mut bad = state.clone();
            bad[key] = value;
            write(&bin, "before", bad.to_string());
            assert!(land_pull_request(&opts).is_err());
            assert!(!bin.join("merged").exists());
        }
        write(&bin, "before", state.to_string());
        opts.dry_run = false;
        assert!(!land_pull_request(&opts).unwrap().ok);
        assert!(m.worktree_dir.exists());
        fs::remove_file(bin.join("merged")).unwrap();
        write(&bin, "after", post.to_string());
        write(&m.worktree_dir, "tracked", "dirty");
        let r = land_pull_request(&opts).unwrap();
        assert!(r.merged && r.synced);
        assert!(r.removed.is_empty() && m.worktree_dir.exists());
        git(&m.worktree_dir, &["restore", "tracked"]).unwrap();
        fs::remove_file(bin.join("merged")).unwrap();
        let r = land_pull_request(&opts).unwrap();
        assert_eq!(r.removed, [m.worktree_dir]);
        let delete_flag = match host {
            GitHost::Github => "--delete-branch",
            GitHost::Gitlab => "--remove-source-branch",
        };
        let calls = fs::read_to_string(bin.join("calls")).unwrap();
        assert!(
            calls
                .lines()
                .any(|line| line.contains(" merge ") && line.contains(delete_flag)),
            "expected {delete_flag} in merge calls: {calls}"
        );
        assert!(
            git(
                p,
                &["show-ref", "--verify", &format!("refs/heads/{}", m.branch)]
            )
            .is_err()
        );
        fs::remove_file(bin.join("merged")).unwrap();
        fs::remove_file(bin.join("calls")).unwrap();
        opts.keep_branch = true;
        assert!(land_pull_request(&opts).unwrap().merged);
        let kept_calls = fs::read_to_string(bin.join("calls")).unwrap();
        assert!(
            !kept_calls.contains(delete_flag),
            "keep_branch must omit {delete_flag}: {kept_calls}"
        );
        fs::remove_file(bin.join("merged")).unwrap();
    }
    let pass = r#"{"verdict":"PASS","summary":"ok","findings":[]}"#;
    fixture_cli(
        &bin,
        "codex",
        r#"
test "$1" = exec
case " $* " in *' -s read-only --json '*' -c cli_auth_credentials_store="file" - '*) ;; *) exit 23 ;; esac
test "$OPENAI_API_KEY" = "$FACTORY_PROXY_NONCE"
test -z "${ANTHROPIC_API_KEY:-}"
while test "$#" -gt 0; do
  case "$1" in -o) shift; output=$1 ;; --output-schema) shift; test -f "$1" ;; esac
  shift
done
cat > /dev/null
cat "$REVIEW_FIXTURE" > "$output"
echo '{"type":"turn.completed","model":"gpt-5-fixture","usage":{"input_tokens":21,"cached_input_tokens":8,"output_tokens":5}}'
if test "${REVIEW_FIXTURE_QUOTA:-}" = 1; then echo 'Error: rate limit exceeded' >&2; fi
"#,
    );
    fixture_cli(
        &bin,
        "claude",
        r#"
case " $* " in *' -p --setting-sources user --restricted --tools Read,Grep,Glob --strict-mcp-config --no-session-persistence --permission-prompts none '*) ;; *) exit 24 ;; esac
test "$ANTHROPIC_API_KEY" = "$FACTORY_PROXY_NONCE"
test -z "${OPENAI_API_KEY:-}"
cat > /dev/null
cat "$REVIEW_FIXTURE"
"#,
    );
    let review_config = config().review;
    let diff = collect_diff_context(p, Some("HEAD"), "main", "origin").unwrap();
    let fixture = bin.join("answer");
    let opts = ReviewGateOptions {
        worktree_dir: p,
        repo_config: &cfg,
        review_config: &review_config,
        diff: &diff,
        scope: None,
        builder_cli: Some(AgentCli::Claude),
        override_cli: None,
        full: true,
        ui: true,
        no_ui: false,
        evidence_root: None,
        evidence_images: &[],
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let addr = "127.0.0.1:13579".parse().unwrap();
    let worktree = p.canonicalize().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let scratch = scratch.path().canonicalize().unwrap();
    let mut spec = SandboxSpec {
        worktree: worktree.clone(),
        policy: factory_sandbox::build_default_policy(
            &worktree,
            &[],
            None,
            None,
            &[],
            SandboxMode::Disabled,
            SandboxNetwork::ProxyOnly(addr),
        ),
    };
    spec.policy.writable.push(scratch.clone());
    spec.policy
        .deny_read
        .extend(["auth.json", ".credentials.json"].map(|file| scratch.join(file)));
    let plan = select_reviewers(&cfg, &diff.changed_files, true, true, false);
    assert_eq!(plan.len(), 4);
    let review = |cli, quota: bool| {
        let mut env = BTreeMap::from([
            ("REVIEW_FIXTURE".into(), fixture.to_str().unwrap().into()),
            ("PATH".into(), std::env::var("PATH").unwrap()),
            ("CODEX_HOME".into(), scratch.to_str().unwrap().into()),
            ("CLAUDE_CONFIG_DIR".into(), scratch.to_str().unwrap().into()),
            ("FACTORY_PROXY_NONCE".into(), "scoped-fixture".into()),
        ]);
        let (key, base, path) = if cli == AgentCli::Codex {
            ("OPENAI_API_KEY", "OPENAI_BASE_URL", "openai/v1")
        } else {
            ("ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL", "anthropic")
        };
        env.insert(key.into(), "scoped-fixture".into());
        env.insert(base.into(), format!("http://{addr}/{path}"));
        if quota {
            env.insert("REVIEW_FIXTURE_QUOTA".into(), "1".into());
        }
        plan.iter()
            .map(|item| {
                rt.block_on(run_sandboxed_review_role_with_options(
                    &opts,
                    item,
                    cli,
                    &factory_sandbox::DisabledBackend,
                    &spec,
                    env.clone(),
                    vec![],
                    false,
                ))
                .unwrap()
            })
            .collect::<Vec<_>>()
    };
    fs::write(&fixture, pass).unwrap();
    for (summary, entry, quota) in review(AgentCli::Codex, false) {
        assert_eq!(
            summary.review.expect("Codex verdict").verdict,
            ReviewVerdict::Pass
        );
        assert!(!quota);
        assert_eq!(entry.model.as_deref(), Some("gpt-5-fixture"));
        let usage = entry.usage.as_ref().unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cached_input_tokens,
                usage.output_tokens
            ),
            (21, 8, 5)
        );
    }
    fs::write(&fixture, "broken").unwrap();
    for (summary, _, quota) in review(AgentCli::Codex, false) {
        assert!(summary.error.is_some());
        assert!(!quota);
    }
    for (summary, _, quota) in review(AgentCli::Codex, true) {
        assert!(quota);
        assert_eq!(
            summary.error.unwrap(),
            VerifyError::QuotaLimited.to_string()
        );
    }
    fs::write(&fixture, format!(
        r#"{{"structured_output":{pass},"usage":{{"input_tokens":7,"output_tokens":2}},"total_cost_usd":0.25,"modelUsage":{{"claude-fixture":{{"outputTokens":2}}}}}}"#
    )).unwrap();
    for (summary, entry, quota) in review(AgentCli::Claude, false) {
        assert_eq!(
            summary.review.expect("Claude verdict").verdict,
            ReviewVerdict::Pass
        );
        assert!(!quota);
        assert_eq!(entry.model.as_deref(), Some("claude-fixture"));
        let usage = entry.usage.as_ref().unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.total_cost_usd
            ),
            (7, 2, Some(0.25))
        );
    }
    for (response, ok, err) in [
        (pass, true, false),
        (r#"{"is_error":true,"result":"ignored"}"#, false, true),
        ("broken", false, true),
        (
            r#"{"verdict":"PASS","summary":"found","findings":[{"severity":"BLOCK","file":"f","line":1,"title":"fail","detail":"detail"}]}"#,
            false,
            false,
        ),
    ] {
        fs::write(&fixture, response).unwrap();
        for (summary, _, quota) in review(AgentCli::Claude, false) {
            assert_eq!(
                summary
                    .review
                    .is_some_and(|v| v.verdict == ReviewVerdict::Pass),
                ok
            );
            assert_eq!(summary.error.is_some(), err);
            assert!(!quota);
        }
    }
}

#[tokio::test]
async fn stack_sandbox_rejection_never_executes_host_hook() {
    use factory_core::{
        SandboxBackend, SandboxError, SandboxMode, SandboxNetwork, SandboxPlatform, SandboxPolicy,
        SandboxSpec, SandboxedCommand,
    };
    struct Denied;
    impl SandboxBackend for Denied {
        fn platform(&self) -> SandboxPlatform {
            SandboxPlatform::LinuxBwrap
        }
        fn run<'a>(
            &'a self,
            _: &'a SandboxSpec,
            cmd: SandboxedCommand,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = std::result::Result<std::process::Output, SandboxError>,
                    > + Send
                    + 'a,
            >,
        > {
            assert_eq!(cmd.args, ["scripts/verify.sh"]);
            Box::pin(async { Err(SandboxError::Unavailable("fixture".into())) })
        }
    }
    let d = repository();
    write(d.path(), "scripts/verify.sh", "touch ran");
    let spec = SandboxSpec {
        worktree: d.path().into(),
        policy: SandboxPolicy {
            mode: SandboxMode::Strict,
            readable: vec![],
            writable: vec![],
            deny_read: vec![],
            deny_write: vec![],
            network: SandboxNetwork::Denied,
        },
    };
    assert!(matches!(
        run_stack_checks(d.path(), &Default::default(), Some((&Denied, &spec))).await,
        Err(VerifyError::Sandbox(_))
    ));
    assert!(!d.path().join("ran").exists());
}

#[test]
fn scan_uses_trusted_policy_includes_and_rechecks_their_contents() {
    let repo = repository();
    let external = tempfile::tempdir().unwrap();
    let policy = external.path();
    write(
        policy,
        "policy.toml",
        "title='parent'\n[extend]\npath='rules.toml'\n",
    );
    let rules = |pattern: &str| {
        format!(
            "title='child'\n[[rules]]\nid='fixture'\ndescription='fixture'\nregex='{pattern}'\n"
        )
    };
    write(policy, "rules.toml", rules("UNMATCHED_[0-9]{12}"));
    write(repo.path(), "rules.toml", rules("UNMATCHED_[0-9]{12}"));
    write(repo.path(), "sample", "MARKER_123456789012");
    snapshot(repo.path());
    let opts = SecretScanOptions {
        config: Some(policy.join("policy.toml")),
        history_only: true,
        ..Default::default()
    };
    let store = factory_store::SqliteStore::open(policy.join("cache.sqlite")).unwrap();
    assert!(
        scan_repo_secrets(repo.path(), &opts, Some(&store))
            .unwrap()
            .ok
    );
    write(policy, "rules.toml", rules("MARKER_[0-9]{12}"));
    let r = scan_repo_secrets(repo.path(), &opts, Some(&store)).unwrap();
    assert!(!r.ok && !r.history_cached);
}

#[test]
fn guidance_is_scoped_to_the_approved_base_and_reversible() {
    use factory_core::BlueprintKind::{Bugfix, Feature};
    let d = repository();
    let other = repository();
    let root = d.path();
    let file = ".factory-policy.json";
    let first = serde_json::json!({"id":"one","blueprint":"bugfix","owner":"team",
        "expires":"2099-01-01","evidence":[Uuid::new_v4()],"text":"Check both callers."});
    let save = |lessons: serde_json::Value| {
        write(
            root,
            file,
            serde_json::json!({"version":1,"guidance":lessons}).to_string(),
        );
        snapshot(root);
    };
    save(serde_json::json!([first]));
    let base = resolve_commit(root, "HEAD").unwrap();
    let mut old = first.clone();
    old["retired"] = true.into();
    let mut next = first.clone();
    next["id"] = "two".into();
    next["supersedes"] = "one".into();
    next["text"] = "Check the shared contract.".into();
    save(serde_json::json!([old, next]));
    assert_eq!(
        approved_guidance(root, &base, Bugfix).unwrap(),
        ["Check both callers."]
    );
    assert_eq!(
        approved_guidance(root, "HEAD", Bugfix).unwrap(),
        ["Check the shared contract."]
    );
    assert!(approved_guidance(root, "HEAD", Feature).unwrap().is_empty());
    assert!(
        approved_guidance(other.path(), "HEAD", Bugfix)
            .unwrap()
            .is_empty()
    );
    save(serde_json::json!([first, next]));
    assert!(audit_policy(root, "HEAD").is_err());
    save(serde_json::json!([next]));
    assert!(approved_guidance(root, "HEAD", Bugfix).is_err());
    next["retired"] = true.into();
    old["supersedes"] = "two".into();
    save(serde_json::json!([old, next]));
    assert!(approved_guidance(root, "HEAD", Bugfix).is_err());
}

#[test]
fn a_proposed_boundary_only_applies_after_owner_adoption() {
    let d = repository();
    let root = d.path();
    let before = resolve_commit(root, "HEAD").unwrap();
    write(
        root,
        ".factory-policy.json",
        r#"{"version":1,"sources":["ui/*.js"],"forbidden_imports":["storage-internals"]}"#,
    );
    snapshot(root);
    let approved = resolve_commit(root, "HEAD").unwrap();
    write(root, "ui/main.js", "import 'storage-internals'");
    let bad = compute_worktree_tree_sha(root).unwrap();
    assert!(
        candidate_policy(root, &before, &bad)
            .unwrap()
            .violations
            .is_empty()
    );
    assert!(
        !candidate_policy(root, &approved, &bad)
            .unwrap()
            .violations
            .is_empty()
    );
    write(root, "ui/main.js", "import 'storage-api'");
    let good = compute_worktree_tree_sha(root).unwrap();
    assert!(
        candidate_policy(root, &approved, &good)
            .unwrap()
            .violations
            .is_empty()
    );
}

#[test]
fn protected_approval_pins_issue_base_and_regression() {
    let d = repository();
    let p = d.path();
    let mut repo = repo_config(p);
    repo.remote_pattern = Some("example/project".into());
    repo.security_globs = vec!["desktop/src/**".into()];
    repo.risk_tier = factory_core::RiskTier::T2;
    let issue = IssueInfo {
        host: factory_core::GitHost::Github,
        number: 3,
        title: "file".into(),
        body: "bug".into(),
        url: "https://github.com/example/project/issues/3".into(),
        state: "open".into(),
        labels: vec!["pilot".into()],
    };
    let paths: Vec<String> = vec![
        "desktop/src/core/transfer.rs".into(),
        "desktop/src/core/tests/long.rs".into(),
    ];
    write(p, &paths[0], "before");
    snapshot(p);
    let base = git(p, &["rev-parse", "HEAD"]).unwrap();
    assert!(protected_inputs(&repo, &base, &paths).unwrap());
    let digest = scope_digest(&repo, &issue, &paths, "pilot", &base).unwrap();
    let mut pinned = SupervisedIssue {
        issue: issue.clone(),
        supervision: IssueScope {
            label: "pilot".into(),
            paths: paths.clone(),
            deadline: 100,
            approval: None,
        },
    };
    assert!(!pinned.eligible(&repo, &issue, 1));
    pinned.supervision.approval = Some(ScopeApproval {
        base: base.clone(),
        digest,
    });
    assert!(pinned.eligible(&repo, &issue, 1));
    assert!(!pinned.eligible(&repo, &issue, 100));
    let mut revised = issue.clone();
    revised.body.push('!');
    assert!(!pinned.eligible(&repo, &revised, 1));
    write(p, &paths[0], "after");
    let tree = compute_worktree_tree_sha(p).unwrap();
    assert!(!pinned.permits_tree(p, &base, &tree).unwrap());
    write(p, &paths[1], "regression");
    let tree = compute_worktree_tree_sha(p).unwrap();
    assert!(pinned.permits_tree(p, &base, &tree).unwrap());
    assert!(!pinned.permits_tree(p, "HEAD", &tree).unwrap());
    write(p, "other", "unexpected");
    assert!(
        !pinned
            .permits_tree(p, &base, &compute_worktree_tree_sha(p).unwrap())
            .unwrap()
    );
    pinned.supervision.paths[0] = "desktop/src/core/other.rs".into();
    assert!(!pinned.eligible(&repo, &issue, 1));
    assert!(!protected_scope(&[
        ".github/src/task.rs".into(),
        paths[1].clone()
    ]));
    assert!(!valid_scope(&[paths[0].clone(), paths[0].clone()]));
}
