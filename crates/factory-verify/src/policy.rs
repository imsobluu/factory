use crate::{
    Result, VerifyError,
    git::{commit, git, git_cmd, names},
    process::checked,
};
use factory_core::{FeatureMap, compile_globs, sha256};
use oxc_allocator::Allocator;
use oxc_ast::{AstKind, ast::ImportDeclarationSpecifier};
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::{GetSpan, SourceType};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    version: u8,
    #[serde(default)]
    guidance: Vec<Lesson>,
    #[serde(default)]
    mutations: Vec<crate::Mutation>,
    #[serde(default)]
    protected_tests: Vec<String>,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default)]
    effect_adapters: Vec<Adapter>,
    #[serde(default)]
    forbidden_imports: Vec<String>,
    #[serde(default)]
    journeys: Vec<Journey>,
    #[serde(default)]
    required: Vec<String>,
    #[serde(alias = "verifier_ed25519")]
    verifier_key: Option<String>,
    suite: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Adapter {
    path: String,
    owner: String,
    reason: String,
    expires: chrono::NaiveDate,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journey {
    id: String,
    flow: String,
    profiles: Vec<String>,
    variants: Vec<String>,
    entries: Vec<String>,
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lesson {
    id: String,
    blueprint: factory_core::BlueprintKind,
    evidence: Vec<factory_core::Uuid>,
    expires: chrono::NaiveDate,
    owner: String,
    text: String,
    #[serde(default)]
    retired: bool,
    #[serde(default)]
    supersedes: Option<String>,
}

fn validate_guidance(policy: &Policy) -> Result<()> {
    if policy.version != 1 {
        return Err(invalid("unsupported policy version"));
    }
    let lessons: BTreeMap<_, _> = policy
        .guidance
        .iter()
        .map(|item| (&item.id, item))
        .collect();
    if lessons.len() != policy.guidance.len() {
        return Err(invalid("duplicate guidance id"));
    }
    let mut replaced = BTreeSet::new();
    for lesson in &policy.guidance {
        if !valid_id(&lesson.id)
            || lesson.owner.trim().is_empty()
            || lesson.text.trim().is_empty()
            || lesson.text.len() > 512
            || lesson.evidence.is_empty()
            || lesson.evidence.iter().any(|id| id.is_nil())
            || lesson.evidence.iter().collect::<BTreeSet<_>>().len() != lesson.evidence.len()
        {
            return Err(invalid("invalid guidance"));
        }
        if let Some(previous) = &lesson.supersedes
            && (!replaced.insert(previous)
                || !lessons
                    .get(previous)
                    .is_some_and(|old| old.retired && old.blueprint == lesson.blueprint))
        {
            return Err(invalid(
                "guidance must replace a retired lesson in the same blueprint",
            ));
        }
    }
    let mut visited = 0;
    for head in lessons.values().filter(|item| !replaced.contains(&item.id)) {
        let mut cursor = Some(*head);
        while let Some(item) = cursor {
            visited += 1;
            cursor = item
                .supersedes
                .as_ref()
                .and_then(|id| lessons.get(id).copied());
        }
    }
    if visited != lessons.len() {
        return Err(invalid("cyclic guidance history"));
    }
    Ok(())
}

pub fn approved_guidance(
    root: &Path,
    base: &str,
    blueprint: factory_core::BlueprintKind,
) -> Result<Vec<String>> {
    let Some(bytes) = blob(root, &commit(root, base)?, ".factory-policy.json")? else {
        return Ok(vec![]);
    };
    let policy: Policy = serde_json::from_slice(&bytes)?;
    validate_guidance(&policy)?;
    let mut lessons = vec![];
    for lesson in policy.guidance {
        if lesson.blueprint == blueprint
            && !lesson.retired
            && lesson.expires > chrono::Utc::now().date_naive()
            && lessons.len() < 8
        {
            lessons.push(lesson.text)
        }
    }
    Ok(lessons)
}

#[derive(Default)]
pub struct CandidatePolicy {
    pub digest: String,
    pub mutations: Vec<crate::Mutation>,
    pub violations: Vec<String>,
    pub cases: BTreeSet<String>,
    pub suite: Option<String>,
    pub verifier_key: Option<String>,
}

fn invalid(s: impl Into<String>) -> VerifyError {
    VerifyError::Invalid(s.into())
}

fn blob(root: &Path, tree: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let entry = git(
        root,
        &["--literal-pathspecs", "ls-tree", "-z", tree, "--", path],
    )?;
    if entry.is_empty() {
        return Ok(None);
    }
    if !entry.starts_with("100644 blob ") && !entry.starts_with("100755 blob ") {
        return Err(invalid(format!("policy requires regular file: {path}")));
    }
    let spec = format!("{tree}:{path}");
    let size = git(root, &["cat-file", "-s", &spec])?
        .parse::<usize>()
        .map_err(|_| invalid("invalid blob size"))?;
    if size > 4 * 1024 * 1024 {
        return Err(invalid(format!("policy input too large: {path}")));
    }
    Ok(Some(checked(
        git_cmd(root).args(["cat-file", "blob", &spec]),
    )?))
}

pub fn candidate_policy(root: &Path, base: &str, tree: &str) -> Result<CandidatePolicy> {
    let base = commit(root, base)?;
    let Some(bytes) = blob(root, &base, ".factory-policy.json")? else {
        return Ok(CandidatePolicy {
            digest: sha256(b"factory-default-v1"),
            ..Default::default()
        });
    };
    let policy: Policy = serde_json::from_slice(&bytes)?;
    validate_guidance(&policy)?;
    let mut out = CandidatePolicy {
        digest: sha256(&bytes),
        ..Default::default()
    };
    let paths = names(
        root,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &base,
            tree,
            "--",
        ],
    )?;
    if !policy.journeys.is_empty()
        || !policy.required.is_empty()
        || policy.verifier_key.is_some()
        || policy.suite.is_some()
    {
        let map = load_map(root, &base)?;
        out.cases = coverage(&policy, &map, &paths)?;
        out.suite = policy.suite.clone();
        out.verifier_key = policy.verifier_key.clone();
    }
    let protected = compile_globs(&policy.protected_tests).map_err(|e| invalid(e.to_string()))?;
    for path in paths.iter().filter(|p| protected.is_match(p)) {
        if blob(root, &base, path)?.is_some() {
            out.violations.push(format!("TEST_CONTRACT restore {path}"))
        }
    }
    let sources = compile_globs(&policy.sources).map_err(|e| invalid(e.to_string()))?;
    for path in paths.iter().filter(|p| sources.is_match(p)) {
        let Some(bytes) = blob(root, tree, path)? else {
            continue;
        };
        let source =
            std::str::from_utf8(&bytes).map_err(|_| invalid("invalid policy source encoding"))?;
        out.violations.extend(analyze(path, source, &policy)?);
        if out.violations.len() >= 100 {
            out.violations.truncate(100);
            break;
        }
    }
    let mut seen = BTreeSet::new();
    for mutation in policy.mutations {
        if !valid_id(&mutation.id)
            || !seen.insert(mutation.id.clone())
            || seen.len() > 16
            || mutation.from.is_empty()
            || mutation.from == mutation.to
            || !Path::new(&mutation.path)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            || mutation.path.starts_with(".git/")
        {
            return Err(invalid("invalid mutation policy"));
        }
        if paths.contains(&mutation.path) {
            out.mutations.push(mutation)
        }
    }
    Ok(out)
}

fn load_map(root: &Path, base: &str) -> Result<FeatureMap> {
    let map: FeatureMap = match (
        blob(root, base, "feature-map.json")?,
        blob(root, base, "feature-map.toml")?,
    ) {
        (Some(json), None) => serde_json::from_slice(&json)?,
        (None, Some(toml)) => toml::from_str(
            std::str::from_utf8(&toml).map_err(|_| invalid("invalid feature map encoding"))?,
        )
        .map_err(|e| invalid(e.to_string()))?,
        _ => return Err(invalid("signed journeys require exactly one feature map")),
    };

    Ok(map)
}

pub fn audit_policy(root: &Path, reference: &str) -> Result<Vec<String>> {
    let base = commit(root, reference)?;
    let bytes = blob(root, &base, ".factory-policy.json")?
        .ok_or_else(|| invalid("no policy at requested base"))?;
    let mut policy: Policy = serde_json::from_slice(&bytes)?;
    let mut report = candidate_policy(root, &base, &base)?.violations;
    let paths = names(root, &["ls-tree", "-r", "--name-only", "-z", &base])?;
    let sources = compile_globs(&policy.sources).map_err(|e| invalid(e.to_string()))?;
    let mut coverage_globs = vec![];
    if !policy.journeys.is_empty() {
        let map = load_map(root, &base)?;
        policy.required = policy.journeys.iter().map(|j| j.id.clone()).collect();
        coverage(&policy, &map, &paths)?;
        for flow in map.flows {
            let globs = compile_globs(flow.paths).map_err(|e| invalid(e.to_string()))?;
            if !paths.iter().any(|p| globs.is_match(p)) {
                report.push(format!("STALE_FLOW {}", flow.name))
            }
            coverage_globs.push(globs);
        }
    }
    for path in paths.iter().filter(|path| sources.is_match(path)) {
        if !coverage_globs.is_empty() && !coverage_globs.iter().any(|g| g.is_match(path)) {
            report.push(format!("UNMAPPED {path}"))
        }
        if let Some(bytes) = blob(root, &base, path)? {
            report.extend(analyze(
                path,
                std::str::from_utf8(&bytes).map_err(|_| invalid("invalid source encoding"))?,
                &policy,
            )?);
        }
    }
    let today = chrono::Utc::now().date_naive();
    for adapter in policy.effect_adapters {
        if adapter.expires <= today
            || !paths.contains(&adapter.path)
            || adapter.owner.trim().is_empty()
            || adapter.reason.trim().is_empty()
        {
            report.push(format!("STALE_ADAPTER {}", adapter.path))
        }
    }
    for lesson in policy.guidance {
        if !lesson.retired && lesson.expires <= today {
            report.push(format!("EXPIRED_GUIDANCE {}", lesson.id))
        }
    }
    Ok(report)
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn coverage(p: &Policy, map: &FeatureMap, paths: &[String]) -> Result<BTreeSet<String>> {
    if p.required.is_empty()
        || !p.suite.as_deref().is_some_and(valid_id)
        || !p
            .verifier_key
            .as_ref()
            .is_some_and(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(invalid(
            "expected mandatory journey, suite version and Ed25519 public key",
        ));
    }
    let mut flows = BTreeSet::new();
    let mut selected = p.required.iter().cloned().collect::<BTreeSet<_>>();
    for flow in &map.flows {
        if !flows.insert(&flow.name) {
            return Err(invalid("duplicate flow name"));
        }
        let globs = compile_globs(&flow.paths).map_err(|e| invalid(e.to_string()))?;
        let linked = p
            .journeys
            .iter()
            .filter(|j| j.flow == flow.name)
            .collect::<Vec<_>>();
        if linked.is_empty() {
            return Err(invalid(format!("unmapped flow {}", flow.name)));
        }
        if paths.iter().any(|path| globs.is_match(path)) {
            selected.extend(linked.iter().map(|j| j.id.clone()));
        }
    }
    let mut ids = BTreeSet::new();
    for j in &p.journeys {
        if !valid_id(&j.id)
            || !ids.insert(&j.id)
            || !flows.contains(&j.flow)
            || [&j.entries, &j.variants, &j.profiles]
                .iter()
                .any(|v| v.is_empty() || v.iter().any(|s| !valid_id(s)))
        {
            return Err(invalid("invalid journey identity, flow or dimensions"));
        }
    }
    if selected
        .iter()
        .chain(p.journeys.iter().flat_map(|j| &j.depends_on))
        .any(|k| !ids.contains(k))
    {
        return Err(invalid("unknown journey"));
    }
    loop {
        let count = selected.len();
        for j in &p.journeys {
            if selected.contains(&j.id) {
                selected.extend(j.depends_on.iter().cloned());
            }
        }
        if count == selected.len() {
            break;
        }
    }
    let mut cases = BTreeSet::new();
    for j in &p.journeys {
        if !selected.contains(&j.id) {
            continue;
        }
        for e in &j.entries {
            for v in &j.variants {
                for profile in &j.profiles {
                    if !cases.insert(format!("journey/{}/{e}/{v}/{profile}", j.id))
                        || cases.len() > 256
                    {
                        return Err(invalid("duplicate journey case or more than 256 cases"));
                    }
                }
            }
        }
    }
    Ok(cases)
}

fn analyze(path: &str, source: &str, policy: &Policy) -> Result<Vec<String>> {
    let allocator = Allocator::default();
    let ty =
        SourceType::from_path(path).map_err(|_| invalid(format!("unsupported source: {path}")))?;
    let parsed = Parser::new(&allocator, source, ty).parse();
    if !parsed.diagnostics.is_empty() {
        return Ok(vec![format!("PARSE {path}: invalid syntax")]);
    }
    let built = SemanticBuilder::new_compiler()
        .with_build_nodes(true)
        .build(&parsed.program);
    if !built.diagnostics.is_empty() {
        return Ok(vec![format!("BIND {path}: invalid bindings")]);
    }
    let semantic = built.semantic;
    let mut findings = vec![];
    let mut emit = |pos: u32, msg: &str| {
        if findings.len() < 100 {
            findings.push(format!("{path}@{pos} {msg}"))
        }
    };
    for comment in &parsed.program.comments {
        emit(
            comment.span.start,
            "COMMENT encode constraints in code or tests",
        );
    }
    let adapter = policy.effect_adapters.iter().any(|a| {
        a.path == path
            && a.expires > chrono::Utc::now().date_naive()
            && !a.reason.trim().is_empty()
            && !a.owner.trim().is_empty()
    });
    let mut namespaces = BTreeSet::new();
    let effect = "REACT_EFFECT derive values in render or use an approved adapter";
    for node in semantic.nodes().iter() {
        let start = node.kind().span().start;
        match node.kind() {
            AstKind::ImportDeclaration(d) => {
                if policy
                    .forbidden_imports
                    .iter()
                    .any(|s| s == d.source.value.as_str())
                {
                    emit(start, "BOUNDARY forbidden import")
                }
                if d.source.value == "react" && !adapter {
                    for s in d.specifiers.iter().flatten() {
                        match s {
                            ImportDeclarationSpecifier::ImportSpecifier(i)
                                if i.imported.name() == "useEffect" =>
                            {
                                emit(start, effect)
                            }
                            ImportDeclarationSpecifier::ImportSpecifier(i)
                                if i.imported.name() != "default" => {}
                            _ => {
                                if let Some(id) = s.local().symbol_id.get() {
                                    namespaces.insert(id);
                                }
                            }
                        }
                    }
                }
            }
            AstKind::ExportFromDeclaration(d)
                if !adapter
                    && d.source.value == "react"
                    && d.specifiers.iter().any(|s| s.local.name() == "useEffect") =>
            {
                emit(start, effect)
            }
            AstKind::ExportAllDeclaration(d) if !adapter && d.source.value == "react" => {
                emit(start, effect)
            }
            AstKind::TSAnyKeyword(_) => emit(start, "TYPE_ANY validate unknown inputs"),
            AstKind::CatchClause(c) if c.body.body.is_empty() => {
                emit(start, "EMPTY_CATCH handle failure")
            }
            AstKind::CallExpression(c) => {
                if let Some(m) = c.callee.as_member_expression()
                    && matches!(m.static_property_name(), Some("skip" | "only" | "todo"))
                    && m.object()
                        .get_identifier_reference()
                        .is_some_and(|id| matches!(id.name.as_str(), "test" | "it" | "describe"))
                {
                    emit(start, "TEST_SELECTION run the full suite")
                }
            }
            _ => (),
        }
    }
    for id in namespaces {
        for reference in semantic.symbol_references(id) {
            let parent = semantic.nodes().parent_kind(reference.node_id());
            let allowed = match parent {
                AstKind::StaticMemberExpression(m) => m.property.name != "useEffect",
                AstKind::ComputedMemberExpression(m) => m
                    .static_property_name()
                    .is_some_and(|name| name != "useEffect"),
                AstKind::TSTypeReference(_) | AstKind::TSQualifiedName(_) => true,
                _ => false,
            };
            if !allowed {
                emit(parent.span().start, effect)
            }
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_bindings_and_rejects_shortcuts() {
        let policy: Policy = serde_json::from_str(
            r#"{"version":1,"effect_adapters":[{"path":"adapter.ts","owner":"web","reason":"sync","expires":"2099-01-01"}],"forbidden_imports":["db"]}"#,
        )
        .unwrap();
        for bad in [
            "import {useEffect as e} from 'react'; e(f)",
            "import * as R from 'react'; R.useEffect(f)",
            "import R from 'react'; R['useEffect'](f)",
            "export {useEffect as e} from 'react'",
            "import 'db'",
            "const value:any=1",
            "// ignored\nfoo()",
            "try{f()}catch{}",
            "test.only('x',f)",
            "const v=<p>{/* bad */}</p>",
        ] {
            assert!(
                !analyze("view.tsx", bad, &policy).unwrap().is_empty(),
                "{bad}"
            );
        }
        for good in [
            "const s='// string'",
            "function useEffect() {}",
            "import R from 'react'; function x(R:Thing){R.useEffect()} R.createElement('div')",
        ] {
            assert!(
                analyze("view.tsx", good, &policy).unwrap().is_empty(),
                "{good}"
            );
        }
        assert!(
            analyze("adapter.ts", "import { useEffect } from 'react'", &policy)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn coverage_unions_mandatory_and_transitive_cases() {
        let mut policy:Policy=serde_json::from_value(serde_json::json!({"version":1,"suite":"orders-v1","verifier_key":"00".repeat(32),"required":["smoke"],"journeys":[
            {"id":"smoke","flow":"health","profiles":["linux"],"entries":["http"],"variants":["ok"]},
            {"id":"checkout","flow":"ui","profiles":["ios","web"],"entries":["button"],"variants":["retry","cancel"],"depends_on":["history"]},
            {"id":"history","flow":"api","profiles":["linux"],"entries":["api"],"variants":["persist"]}
        ]})).unwrap();
        let map = FeatureMap {
            flows: ["health", "ui", "api"]
                .into_iter()
                .map(|name| factory_core::FeatureFlow {
                    name: name.into(),
                    paths: vec![format!("{name}/**")],
                    checks: vec![],
                })
                .collect(),
        };
        assert_eq!(coverage(&policy, &map, &[]).unwrap().len(), 1);
        assert_eq!(
            coverage(&policy, &map, &["ui/cart.ts".into()])
                .unwrap()
                .len(),
            6
        );
        policy.journeys[1].depends_on.push("missing".into());
        assert!(coverage(&policy, &map, &[]).is_err());
    }
}
