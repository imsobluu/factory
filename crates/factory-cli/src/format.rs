use crate::Result;
use factory_core::*;
use serde::Deserialize;
use serde_json::Value;

fn cell(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(cell).collect::<Vec<_>>().join(","),
        v => v.to_string(),
    }
}
fn rows(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "expected a list from coordinator".into())
}
fn time(v: &Value) -> String {
    v.as_i64()
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map(|t| t.format("%Y-%m-%d %H:%MZ").to_string())
        .unwrap_or_else(|| "-".into())
}

fn worker_resources(worker: &Value) -> String {
    if worker["status"] != "online" {
        return "-".into();
    }
    let Ok(resources) = WorkerResources::deserialize(&worker["resources"]) else {
        return "-".into();
    };
    if !resources.is_valid() {
        return "-".into();
    }
    let cores = resources.cpu_cores;
    let cpu = match resources.cpu_usage_pct {
        Some(pct) => format!("{pct:.1}% / {cores}c"),
        None => format!("{cores}c"),
    };
    let gib = |bytes: u64| bytes as f64 / 1024_f64.powi(3);
    let disk_used_bytes = resources
        .disk_total_bytes
        .saturating_sub(resources.disk_free_bytes);
    format!(
        "CPU {cpu} · RAM {:.1}/{:.1} GiB · Disk {:.1}/{:.1} GiB used",
        gib(resources.mem_used_bytes),
        gib(resources.mem_total_bytes),
        gib(disk_used_bytes),
        gib(resources.disk_total_bytes),
    )
}

pub fn status(repos: &Value, workers: &Value) -> Result<()> {
    let coordinator_build = repos["coordinator_build_id"].as_str().unwrap_or("-");
    let target = repos["target_version"].as_str();
    println!(
        "Coordinator build {coordinator_build:.7}\tRollout target {}\n",
        target.unwrap_or("-")
    );
    println!(
        "REPO\tHOST\tVISIBILITY\tBRANCH\tCHECKS\tHOLDOUT\tWORKTREES\tTIER\tREQUIRED TAGS\tLAST VERDICT\tUPDATED"
    );
    for r in rows(&repos["repos"])? {
        let c = &r["checkout"];
        println!(
            "{}\t{}\t{}\t{}{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            cell(&r["name"]),
            cell(&r["host"]),
            if r["public"] == true {
                "public"
            } else {
                "private"
            },
            cell(&c["branch"]),
            if c["dirty"] == true { "*" } else { "" },
            cell(&c["checks"]),
            if c["holdout_ready"] == true {
                "ready"
            } else {
                "missing"
            },
            cell(&c["worktrees"]),
            cell(&r["risk_tier"]),
            cell(&r["required_tags"]),
            cell(&r["latest_status"]),
            time(&r["latest_updated_at"])
        );
    }
    println!(
        "\nWORKER\tLABEL\tOS/ARCH\tHOST GROUP\tSTATUS\tTAGS\tACTIVE RUN\tBUILD ID\tROLLOUT\tRESOURCES"
    );
    for w in rows(workers)? {
        let build_id = w["build_id"].as_str();
        let rollout = match (build_id, target) {
            (None, _) => "build unknown",
            (Some(_), None) => "no rollout target",
            (Some(build), Some(target)) if build == target => "up-to-date",
            (Some(_), Some(_)) => "outdated",
        };
        let mut status = cell(&w["status"]);
        let pressure = &w["resource_pressure"];
        if let (Some(resource), Some(source)) = (
            pressure["resource"].as_str(),
            pressure["worker_id"].as_str(),
        ) {
            status = format!("{status} (new runs paused: {resource} pressure from {source})");
        }
        println!(
            "{}\t{}\t{}/{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            cell(&w["worker_id"]),
            cell(&w["label"]),
            cell(&w["os"]),
            cell(&w["arch"]),
            cell(&w["host_group"]),
            status,
            cell(&w["tags"]),
            cell(&w["active_run_id"]),
            build_id.unwrap_or("-"),
            rollout,
            worker_resources(w)
        );
    }
    Ok(())
}
pub fn runs(v: &Value) -> Result<()> {
    println!("RUN ID\tREPO\tBLUEPRINT\tTIER\tSTATUS\tPHASE\tCOST\tUPDATED");
    for r in rows(v)? {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t${:.4}\t{}",
            cell(&r["run_id"]),
            cell(&r["repo"]),
            cell(&r["blueprint"]),
            cell(&r["risk_tier"]),
            cell(&r["status"]),
            cell(&r["phase"]),
            r["cost_usd"].as_f64().unwrap_or_default(),
            time(&r["updated_at"])
        );
    }
    Ok(())
}
pub fn stats(v: &Value) -> Result<()> {
    let s: StoreStats = serde_json::from_value(v.clone())?;
    println!(
        "{} completed, {} passed | pass rate {:.1}% | pass@1 {:.1}%\nAverage repairs {:.2} (including {:.2} review fixes)\nCost ${:.4} | tokens {} input / {} output",
        s.completed,
        s.passed,
        s.pass_rate * 100.,
        s.pass_at_one * 100.,
        s.avg_repairs,
        s.avg_review_fixes,
        s.total_usage.cost_usd,
        s.total_usage.input_tokens,
        s.total_usage.output_tokens
    );
    for (role, r) in s.reviewers {
        println!(
            "{role:?} blocked {}/{} ({:.1}%)",
            r.blocks,
            r.turns,
            r.block_rate * 100.
        );
    }
    println!("Top Recurring BLOCK Findings (candidates for factory compact)");
    let findings = rows(&v["top_recurring_findings"])?;
    if findings.is_empty() {
        println!("None in this period.");
    }
    for r in findings {
        println!(
            "{} × {}  {}",
            cell(&r["occurrences"]),
            cell(&r["file"]),
            cell(&r["title"])
        );
    }
    Ok(())
}
pub fn proof(p: &ProofPacket, finalized: bool) {
    println!(
        "Proof Packet  {}  {}  {:?}  {:?}\nVerdict {:?} ({})",
        p.run_id,
        p.repo,
        p.blueprint,
        p.risk_tier,
        p.status,
        if finalized { "final" } else { "in progress" }
    );
    for (idx, attempt) in p.verification_attempts.iter().enumerate() {
        println!(
            "Verification {}  {}  {}",
            idx + 1,
            attempt.plan.tree,
            if attempt.blockers.is_empty() {
                "required checks passed".to_owned()
            } else {
                attempt.blockers.join(", ")
            }
        );
    }
    if finalized && p.verification_attempts.is_empty() {
        println!("No publication evidence recorded")
    }
    if let Some(routing) = &p.builder_routing {
        println!("{}", routing.summary());
    }
    println!(
        "Branch {} | base {}\nSealed tree {} | commit {}",
        p.branch.as_deref().unwrap_or("-"),
        p.base_sha.as_deref().unwrap_or("-"),
        p.verified_tree_sha.as_deref().unwrap_or("-"),
        p.commit_sha.as_deref().unwrap_or("-")
    );
    if p.repro.required {
        println!(
            "Repro  base failed {:?}, patched passed {:?}  {}",
            p.repro.base_failed,
            p.repro.patched_passed,
            p.repro.test_command.as_deref().unwrap_or("")
        );
    } else {
        println!("Repro  not required");
    }
    if p.verify.mode == "pending" {
        println!("Verify  pending");
    } else {
        println!(
            "Verify  {} | tamper {} | secrets {}",
            p.verify.mode, p.verify.tamper_ok, p.verify.secrets_ok
        );
    }
    for step in &p.verify.steps {
        println!(
            "  {}  {}  {} ms",
            step.name,
            if step.ok { "PASS" } else { "FAIL" },
            step.duration_ms
        );
    }
    println!(
        "Holdout  {}  {} ms",
        p.holdout.status, p.holdout.duration_ms
    );
    if let Some(symptom) = &p.holdout.symptom_summary {
        println!("{symptom}");
    }
    for e in &p.holdout.evidence {
        println!("  {}  {}", e.filename, e.sha256);
    }
    if p.review.results.is_empty() {
        println!("Review  no verdicts recorded");
    }
    for r in &p.review.results {
        println!(
            "Review  {:?} ({:?}) {}",
            r.role,
            r.cli,
            r.review
                .as_ref()
                .map(|s| format!("{:?}  {}", s.verdict, s.summary))
                .unwrap_or_else(|| "no verdict".into())
        );
    }
    for event in &p.account_events {
        println!("{event}");
    }
    println!(
        "Cost  ${:.4} | tokens {} input / {} output\n{}",
        p.cost.total_usd, p.cost.input_tokens, p.cost.output_tokens, p.diff_stat
    );
    if let Some(url) = &p.pr_url {
        println!("{url}");
    }
}

pub fn proof_turns(turns: &Value) -> Result<()> {
    for turn in rows(turns)? {
        let setting = |key| {
            turn[key]
                .as_str()
                .filter(|value| !value.is_empty())
                .unwrap_or("unknown")
                .escape_default()
        };
        println!(
            "Turn  {} ({})  [Model {}] [Effort {}]",
            setting("role"),
            setting("cli"),
            setting("model"),
            setting("effort"),
        );
    }
    Ok(())
}
