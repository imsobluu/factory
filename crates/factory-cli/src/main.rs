mod args;
mod broker_token;
mod client;
mod discovery;
mod evaluate;
mod format;
mod local;
mod qualification;
mod tasks;

use args::{Cli, Command};
use clap::Parser;
use client::Api;
use factory_core::*;
use factory_worker::{RemoteWorkerConfig, ResumeTaskOptions};
use local::Local;
use serde_json::Value;
use std::{path::Path, process::ExitCode, sync::Arc, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const STACK_SIZE_BYTES: usize = 8 * 1024 * 1024;

pub(crate) const CLI_BUILD_ID: &str = match option_env!("FACTORY_BUILD_ID") {
    Some(id) => id,
    None => factory_core::DEFAULT_BUILD_ID,
};

fn main() -> ExitCode {
    factory_core::set_build_id(CLI_BUILD_ID);
    let cli = Cli::parse();
    if let Command::BrokerToken { socket_path, nonce } = cli.command {
        return match broker_token::run(&socket_path, &nonce) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("factory: {e}");
                ExitCode::FAILURE
            }
        };
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let handle = std::thread::Builder::new()
        .name("factory-main".into())
        .stack_size(STACK_SIZE_BYTES)
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(STACK_SIZE_BYTES)
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("factory: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match rt.block_on(Box::pin(execute(cli))) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("factory: {e}");
                    ExitCode::FAILURE
                }
            }
        });
    match handle {
        Ok(join) => join.join().unwrap_or(ExitCode::FAILURE),
        Err(e) => {
            eprintln!("factory: {e}");
            ExitCode::FAILURE
        }
    }
}
async fn execute(cli: Cli) -> Result<()> {
    use Command::*;
    if let BrokerToken {
        ref socket_path,
        ref nonce,
    } = cli.command
    {
        return broker_token::run(socket_path, nonce);
    }
    let remote = cli.server.is_some();
    let shared = matches!(
        cli.command,
        Status
            | Runs { .. }
            | Stats { .. }
            | Proof { .. }
            | Run(_)
            | Hunt { .. }
            | Compact { .. }
            | Watch { .. }
    );
    let worker = matches!(cli.command, Worker { .. });
    let upgrade = matches!(cli.command, Upgrade);
    if remote && !shared && !worker && !upgrade {
        return Err("this command operates locally; omit --server and unset FACTORY_SERVER".into());
    }
    let local = if (!remote || worker) && !upgrade {
        Some(Local::load(cli.root)?)
    } else {
        None
    };
    let local_ref = || local.as_ref().ok_or("local configuration required");
    let api = || Api::new(local.as_ref(), cli.server.as_deref(), cli.token.clone());
    match cli.command {
        Upgrade => {
            let server = cli
                .server
                .as_deref()
                .ok_or("upgrade requires --server or FACTORY_SERVER")?;
            let executable = std::env::current_exe()?.canonicalize()?;
            let token = cli.token.as_deref();
            match Box::pin(factory_worker::upgrade(server, token, &executable)).await? {
                Some(version) => println!("Installed Factory {version}"),
                None => println!("No Factory upgrade available"),
            }
        }
        Status => {
            let api = api()?;
            let details = [("details", "true".into())];
            let (repos, workers) = tokio::try_join!(
                api.call("status", &details, None),
                api.call("workers", &[], None)
            )?;
            format::status(&repos, &workers)?;
        }
        Automation { action } => qualification::control(local_ref()?, action)?,
        Qualify { repo } => qualification::report(local_ref()?, &repo)?,
        Doctor => local_ref()?.doctor()?,
        Runs {
            repo,
            status,
            limit,
        } => {
            let mut q = vec![("limit", limit.to_string())];
            if let Some(r) = repo {
                q.push(("repo", r));
            }
            if let Some(s) = status {
                q.push((
                    "status",
                    serde_json::to_value(s)?
                        .as_str()
                        .ok_or("invalid status")?
                        .into(),
                ));
            }
            format::runs(&api()?.call("runs", &q, None).await?)?;
        }
        Stats { repo, days } => {
            let mut q = vec![("days", days.to_string())];
            if let Some(r) = repo {
                q.push(("repo", r));
            }
            format::stats(&api()?.call("stats", &q, None).await?)?;
        }
        Proof { run_id, json } => {
            let api = api()?;
            let route = format!("runs/{run_id}");
            let v = api.call(&format!("{route}/proof"), &[], None).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                let run = api.call(&route, &[], None).await?;
                format::proof(&serde_json::from_value(v.clone())?, v["finalized"] == true);
                if v["finalized"] != true
                    && let Some(message) = run["events"].as_array().and_then(|events| {
                        events
                            .iter()
                            .rev()
                            .filter_map(|event| event["message"].as_str())
                            .find(|message| message.starts_with(BUILDER_ROUTING_EVENT_PREFIX))
                    })
                {
                    println!("{}", message.escape_debug());
                }
                format::proof_turns(&run["turns"])?;
            }
        }
        Init {
            repo,
            cwd,
            dry_run,
            force,
        } => {
            let l = local_ref()?;
            let t = l.target(Some(&repo), cwd.as_deref())?;
            let mut cfg = t.config.clone();
            cfg.path = t.repo_dir;
            let result = factory_verify::init_repo_factory(
                t.name,
                &cfg,
                &l.config.factory.holdouts_dir,
                dry_run,
                force,
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        Qa(args) => Box::pin(discovery::qa(local_ref()?, args)).await?,
        Assess {
            repo,
            path,
            base,
            issue,
            label,
        } => discovery::assess(local_ref()?, &repo, &path, &base, issue.zip(label))?,
        Dispatch {
            repo,
            approver,
            label,
            max_budget_usd,
            draft_pr,
        } => discovery::dispatch(
            local_ref()?,
            &repo,
            &label,
            &approver,
            max_budget_usd,
            draft_pr,
        )?,
        Audit { repo, base } => {
            let target = local_ref()?.target(Some(&repo), None)?;
            let findings = factory_verify::audit_policy(&target.repo_dir, &base)?;
            println!("{}", serde_json::to_string_pretty(&findings)?);
            if !findings.is_empty() {
                return Err("policy audit found drift".into());
            }
        }
        Evaluate { manifest } => evaluate::evaluate(local_ref()?, &manifest)?,
        Issues {
            repo,
            cwd,
            label,
            limit,
        } => {
            let t = local_ref()?.target(Some(&repo), cwd.as_deref())?;
            let mut cfg = t.config.clone();
            cfg.path = t.repo_dir;
            for i in factory_verify::list_issues(&cfg, label.as_deref(), limit)? {
                println!("#{}  {}  {}", i.number, i.title, i.url);
            }
        }
        Run(run) => {
            Box::pin(tasks::dispatch(
                *run,
                local.as_ref(),
                if remote { Some(api()?) } else { None }.as_ref(),
            ))
            .await?
        }
        Hunt {
            repo,
            kind,
            task,
            draft_pr,
            dry_run,
        } => {
            Box::pin(tasks::dispatch(
                tasks::hunt(repo, kind, task, draft_pr, dry_run),
                local.as_ref(),
                if remote { Some(api()?) } else { None }.as_ref(),
            ))
            .await?
        }
        Compact {
            repo,
            days,
            min_count,
            draft_pr,
            dry_run,
        } => {
            let api = api()?;
            let v = api
                .call(
                    "findings",
                    &[
                        ("repo", repo.clone()),
                        ("severity", "BLOCK".into()),
                        ("days", days.to_string()),
                    ],
                    None,
                )
                .await?;
            if let Some(run) = tasks::compact(repo, &v, min_count, draft_pr, dry_run)? {
                Box::pin(tasks::dispatch(run, local.as_ref(), Some(&api))).await?;
            }
        }
        Resume {
            run_id,
            renew_verification,
            verification_until,
            ..
        } => {
            let l = local_ref()?;
            let db = l.store(false)?;
            let r = db.get_run(run_id)?.ok_or("unknown run")?;
            let (mut options, _providers) = l.task_options(&db, r.request, None).await?;
            if let Some(tree) = renew_verification {
                options.renew_verification(db.as_ref(), tree, verification_until)?;
            }
            tasks::outcome(
                Box::pin(factory_worker::resume_factory_task(
                    ResumeTaskOptions { options },
                    db.as_ref(),
                ))
                .await?,
            )?;
        }
        Fleet {
            tasks,
            concurrency,
            draft_pr,
            dry_run,
        } => {
            let local = local_ref()?;
            Box::pin(tasks::fleet(local, &tasks, concurrency, draft_pr, dry_run)).await?
        }
        Land {
            repo,
            number,
            ready,
            strategy,
            skip_checks,
            dry_run,
            keep_branch,
        } => {
            use factory_verify::{LandOptions, MergeStrategy, land_pull_request};
            let l = local_ref()?;
            let t = l.target(Some(&repo), None)?;
            let strategy = match strategy.as_str() {
                "squash" => MergeStrategy::Squash,
                "rebase" => MergeStrategy::Rebase,
                "merge" => MergeStrategy::Merge,
                _ => return Err("invalid strategy".into()),
            };
            let result = land_pull_request(&LandOptions {
                repo_name: t.name,
                repo_config: t.config,
                worktrees_root: &l.root.join("worktrees"),
                number,
                ready,
                strategy,
                skip_checks,
                dry_run,
                keep_branch,
            })?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            if !result.ok {
                return Err("landing failed".into());
            }
        }
        Verify {
            target,
            skip_repo_hook,
            base,
            unsafe_no_sandbox,
        } => {
            let l = local_ref()?;
            Box::pin(l.verify(
                &l.target(target.repo.as_deref(), target.cwd.as_deref())?,
                skip_repo_hook,
                unsafe_no_sandbox,
                &base,
                Duration::from_secs(300),
            ))
            .await?;
        }
        Holdout {
            target,
            evidence,
            unsafe_no_sandbox,
        } => {
            local_ref()?
                .standalone_holdout(target, evidence, unsafe_no_sandbox)
                .await?
        }
        Gate {
            target,
            base,
            evidence,
            review,
            unsafe_no_sandbox,
            dry_run,
        } => {
            Box::pin(local_ref()?.gate(target, base, review, evidence, dry_run, unsafe_no_sandbox))
                .await?
        }
        Server {
            bind,
            release_dir,
            drain_file,
            update_trigger_file,
        } => {
            let l = local_ref()?;
            let mut o = factory_server::ServerOptions::new(
                l.config.clone(),
                l.store(false)?,
                l.root.join("runs"),
            );
            if let Some(bind) = bind {
                o.bind = bind;
            }
            o.server_token = cli.token;
            o.release_dir = release_dir;
            o.drain_file = drain_file;
            o.update_trigger_file = update_trigger_file;
            o.config_root = Some(l.root.clone());
            let handle = Box::pin(factory_server::start_server(o)).await?;
            println!("Proof-Packet Operator UI  http://{}/", handle.addr);
            factory_worker::shutdown_signal().await?;
            handle.shutdown().await?;
        }
        Worker {
            worker_id,
            tags,
            poll_ms,
            health_bind,
        } => {
            let server = cli
                .server
                .ok_or("worker requires --server or FACTORY_SERVER")?;
            let l = local_ref()?;
            let worker_id = worker_id
                .or_else(|| std::env::var("COMPUTERNAME").ok())
                .or_else(|| std::env::var("HOSTNAME").ok())
                .or_else(|| {
                    std::process::Command::new("hostname")
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .and_then(|o| String::from_utf8(o.stdout).ok())
                        .map(|s| s.trim().into())
                })
                .ok_or("specify --worker-id")?;
            Box::pin(factory_worker::run_remote_worker(
                RemoteWorkerConfig {
                    server,
                    token: cli.token,
                    worker_id,
                    factory_root: l.root.clone(),
                    config: Arc::new(l.config.clone()),
                    extra_tags: tags,
                    poll_interval: Duration::from_millis(poll_ms),
                    health_bind,
                    upgrade_executable: Some(std::env::current_exe()?.canonicalize()?),
                },
                l.store(true)?,
                std::future::pending(),
            ))
            .await?;
        }
        Watch {
            source,
            payload,
            auto_enqueue,
        } => {
            let v: Value = if payload == Path::new("-") {
                serde_json::from_reader(std::io::stdin().lock())?
            } else {
                serde_json::from_reader(std::fs::File::open(payload)?)?
            };
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &api()?
                        .call(
                            &format!("intake/{source}"),
                            &[("auto_enqueue", auto_enqueue.to_string())],
                            Some(v)
                        )
                        .await?
                )?
            );
        }
        Worktrees { repo } => {
            println!("RUN ID\tREPO\tBRANCH\tDIRTY\tPATH");
            for w in factory_verify::list_worktrees(
                &local_ref()?.root.join("worktrees"),
                repo.as_deref(),
            )? {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    w.run_id,
                    w.repo_name,
                    w.branch,
                    w.dirty,
                    w.worktree_dir.display()
                );
            }
        }
        Clean {
            repo,
            all,
            force,
            delete_branch,
        } => tasks::clean(local_ref()?, repo.as_deref(), all, force, delete_branch)?,
        BrokerToken { socket_path, nonce } => broker_token::run(&socket_path, &nonce)?,
    }
    Ok(())
}

#[test]
fn execute_future_fits_stack_budget() {
    let future = execute(Cli {
        root: None,
        server: None,
        token: None,
        command: Command::Status,
    });
    let size = std::mem::size_of_val(&future);
    assert!(size <= 16 * 1024, "CLI execute future is {size} bytes");
}
