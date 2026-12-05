use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::Command as Process;

use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::Value;

use crate::clef::{Answer, ClefRequest, Model, Question};
use crate::decision::{
    EXIT_ESCALATE, EXIT_NEGATIVE, EXIT_OK, SwitchDecision, decide_switch, parse_options,
};
use crate::extract::{ExtractedField, FieldSpec, extract, load_fields, parse_field_flag};
use crate::{
    GlobalOpts, build_client, emit_output, extract_choice, extract_noul, extract_score, read_input,
};

const ACTIONABLE_MIN: f64 = 0.5;

const READINESS: [(&str, &str); 3] = [
    (
        "ready_for_agent",
        "Well-specified, self-contained work an agent can implement without further input",
    ),
    (
        "needs_clarification",
        "Missing requirements, acceptance criteria, or reproduction details",
    ),
    (
        "human_only",
        "Needs human judgment, access, credentials, product decisions, or coordination",
    ),
];

const PR_STATUS: [(&str, &str); 5] = [
    (
        "ready_to_merge",
        "Approved or uncontroversial, checks green, nothing outstanding",
    ),
    (
        "needs_rebase",
        "Conflicts with or is behind the base branch",
    ),
    (
        "ci_broken",
        "Checks fail or the change breaks the build/tests",
    ),
    (
        "awaiting_human",
        "Needs a human review, decision, or approval",
    ),
    (
        "unaddressed_comments",
        "Reviewer feedback is still unresolved",
    ),
];

const RISK_LEVELS: [&str; 4] = [
    "trivial: docs, comments, or formatting only",
    "low: small, contained change with tests",
    "moderate: behavior change across several components",
    "high: security, data, infra, or broad behavior change",
];

const THREAD_FIELDS: [(&str, &str); 4] = [
    ("change_requests", "Concrete changes participants asked for"),
    ("decisions", "Decisions or agreements reached"),
    ("blocking_questions", "Open questions that block progress"),
    ("referenced_files", "File paths referenced"),
];

#[derive(Debug, Subcommand)]
pub enum GhCommand {
    /// Issue readiness & intake gate (@cf/cloudflare/clairic + @cf/cloudflare/clef)
    ///
    /// Exit codes: 0=ready, 1=needs clarification or human only, 3=escalate, 2=error
    Issue(IssueArgs),

    /// PR state & auto-merge gate (@cf/cloudflare/clef)
    ///
    /// Exit codes: 0=auto-merge, 1=blocked by metadata guardrails, 3=needs human, 2=error
    Pr(PrArgs),

    /// Compress an issue/PR thread into a brief (@cf/cloudflare/clef-flash + clairic)
    ///
    /// Exit codes: 0=ok, 2=error
    Thread(ThreadArgs),
}

#[derive(Debug, Args)]
pub struct IssueArgs {
    /// Issue number or URL (via `gh issue view`); omit to read stdin or --file
    target: Option<String>,

    /// Field spec as NAME[:text|number|list][=INSTRUCTIONS]
    #[arg(short = 'F', long = "field")]
    fields: Vec<String>,

    /// Required field (same syntax as --field); a null value blocks agent:implement
    #[arg(short = 'R', long = "required-field")]
    required: Vec<String>,

    /// Path to JSON field schema file
    #[arg(long)]
    schema: Option<PathBuf>,

    /// Candidate label as KEY or KEY=DESCRIPTION (repeat at least twice)
    #[arg(long = "label")]
    labels: Vec<String>,

    /// Minimum calibrated `top_prob` to accept the readiness class or label
    #[arg(long, default_value_t = 0.85)]
    threshold: f64,
}

#[derive(Debug, Args)]
pub struct PrArgs {
    /// PR number or URL (via `gh pr view/checks/diff`); omit to read `gh pr view --json`
    /// output (optionally with a `checks` array from `gh pr checks --json`) from stdin or --file
    target: Option<String>,

    /// Local diff file to review instead of `gh pr diff`
    #[arg(long)]
    diff: Option<PathBuf>,

    /// Minimum calibrated `top_prob` to accept the status class
    #[arg(long, default_value_t = 0.85)]
    threshold: f64,

    /// Minimum `safe_to_auto_merge` probability
    #[arg(long, default_value_t = 0.90)]
    high: f64,

    /// Maximum `risk_score` (0..3) allowed for auto-merge
    #[arg(long, default_value_t = 1.0)]
    max_risk: f64,
}

#[derive(Debug, Args)]
pub struct ThreadArgs {
    /// Issue/PR number or URL; omit to read `gh issue/pr view --json` from stdin or --file
    target: Option<String>,

    /// Treat a numeric target as a pull request
    #[arg(long)]
    pr: bool,
}

pub fn run(global: &GlobalOpts, command: GhCommand) -> Result<i32, String> {
    match command {
        GhCommand::Issue(args) => run_issue(global, &args),
        GhCommand::Pr(args) => run_pr(global, &args),
        GhCommand::Thread(args) => run_thread(global, &args),
    }
}

#[derive(Serialize)]
struct IssueOutput {
    readiness: String,
    probability: f64,
    agent_implement: bool,
    missing: Vec<String>,
    label: Option<String>,
    fields: BTreeMap<String, ExtractedField>,
}

fn run_issue(global: &GlobalOpts, args: &IssueArgs) -> Result<i32, String> {
    let mut specs = if args.schema.is_some() || !args.fields.is_empty() {
        load_fields(args.schema.as_deref(), &args.fields).map_err(|e| e.to_string())?
    } else {
        BTreeMap::new()
    };
    let mut required = Vec::new();
    for raw in &args.required {
        let (name, spec) = parse_field_flag(raw).map_err(|e| e.to_string())?;
        // A bare name may refer to a field already defined by --schema/--field.
        if raw.contains([':', '=']) || !specs.contains_key(&name) {
            specs.insert(name.clone(), spec);
        }
        required.push(name);
    }
    let mut questions = BTreeMap::from([(
        "readiness".to_string(),
        Question::Choice {
            instructions: "How ready is this issue for an autonomous coding agent?".to_string(),
            criteria: criteria(&READINESS),
        },
    )]);
    if !args.labels.is_empty() {
        let criteria = parse_options(&args.labels).map_err(|e| e.to_string())?;
        let instructions = "Which label best fits this issue?".to_string();
        questions.insert(
            "label".to_string(),
            Question::Choice {
                instructions,
                criteria,
            },
        );
    }

    let mut state = match target(args.target.as_deref()) {
        Some(t) => render_thread(&gh_json(&[
            "issue",
            "view",
            t,
            "--json",
            "title,body,comments",
        ])?),
        None => read_input(None, global.file.as_ref())?,
    };
    let client = build_client(global)?;
    let fields = if specs.is_empty() {
        BTreeMap::new()
    } else {
        let (res, _) = extract(&client, state.clone(), specs).map_err(|e| e.to_string())?;
        res.fields
    };
    let missing = missing_required(&fields, &required);
    if !missing.is_empty() {
        let _ = write!(
            state,
            "\n\nMissing required information: {}",
            missing.join(", ")
        );
    }

    let model = global.model.unwrap_or(Model::Clef);
    let req = ClefRequest {
        model: model.slug(),
        state,
        questions,
    };
    let (res, _) = client.run(model, &req).map_err(|e| e.to_string())?;
    let (readiness, probability) = gated(&res.answers, "readiness", args.threshold)?;
    let mut readiness = readiness.unwrap_or_else(|| "escalate".to_string());
    if !missing.is_empty() && readiness != "human_only" {
        readiness = "needs_clarification".to_string();
    }
    let label = if res.answers.contains_key("label") {
        gated(&res.answers, "label", args.threshold)?
            .0
            // Never let a label bypass the readiness gate for agent work.
            .filter(|l| l != "agent:implement" || readiness == "ready_for_agent")
    } else {
        None
    };

    let mut plain = readiness.clone();
    if !missing.is_empty() {
        let _ = write!(plain, "\nmissing: {}", missing.join(", "));
    }
    if let Some(l) = &label {
        let _ = write!(plain, "\nlabel: {l}");
    }
    let code = match readiness.as_str() {
        "ready_for_agent" => EXIT_OK,
        "escalate" => EXIT_ESCALATE,
        _ => EXIT_NEGATIVE,
    };
    let output = IssueOutput {
        agent_implement: readiness == "ready_for_agent",
        readiness,
        probability,
        missing,
        label,
        fields,
    };
    emit_output(global, &plain, &output)?;
    Ok(code)
}

#[derive(Serialize)]
struct PrOutput {
    status: String,
    status_probability: f64,
    safe_to_auto_merge: f64,
    risk_score: f64,
    auto_merge: bool,
    blockers: Vec<String>,
}

fn run_pr(global: &GlobalOpts, args: &PrArgs) -> Result<i32, String> {
    let target = target(args.target.as_deref());
    let pr = if let Some(t) = target {
        fetch_pr(t)?
    } else {
        let raw = read_input(None, global.file.as_ref())?;
        serde_json::from_str(&raw).map_err(|e| format!("expected gh pr view JSON: {e}"))?
    };
    let diff = match (&args.diff, target) {
        (Some(p), _) => {
            fs::read_to_string(p).map_err(|e| format!("failed to read {}: {e}", p.display()))?
        }
        (None, Some(t)) => gh(&["pr", "diff", t])?,
        (None, None) => String::new(),
    };
    let blockers = pr_blockers(&pr);

    let s = |k: &str| pr[k].as_str().unwrap_or("unknown");
    let mut state = render_thread(&pr);
    let _ = writeln!(
        state,
        "\nstate: {}, draft: {}, mergeable: {}, merge state: {}, review decision: {}\nchecks:",
        s("state"),
        pr["isDraft"],
        s("mergeable"),
        s("mergeStateStatus"),
        s("reviewDecision"),
    );
    for c in pr["checks"].as_array().into_iter().flatten() {
        let _ = writeln!(state, "- {}: {}", c["name"], c["bucket"]);
    }
    let _ = write!(state, "\ndiff:\n{diff}");

    let questions = BTreeMap::from([
        (
            "status".to_string(),
            Question::Choice {
                instructions: "What is the merge status of this pull request?".to_string(),
                criteria: criteria(&PR_STATUS),
            },
        ),
        (
            "safe_to_auto_merge".to_string(),
            Question::Noul {
                instructions: "Is this pull request safe to merge without further human review?"
                    .to_string(),
            },
        ),
        (
            "risk_score".to_string(),
            Question::Score {
                instructions: "How risky is merging this change?".to_string(),
                criteria: RISK_LEVELS.map(String::from).to_vec(),
            },
        ),
    ]);
    let model = global.model.unwrap_or(Model::Clef);
    let req = ClefRequest {
        model: model.slug(),
        state,
        questions,
    };
    let (res, _) = build_client(global)?
        .run(model, &req)
        .map_err(|e| e.to_string())?;
    let (status, status_probability) = gated(&res.answers, "status", args.threshold)?;
    let status = status.unwrap_or_else(|| "escalate".to_string());
    let safe = extract_noul(&res.answers, "safe_to_auto_merge")?;
    let (risk, ..) = extract_score(&res.answers, "risk_score")?;
    let auto_merge = blockers.is_empty()
        && status == "ready_to_merge"
        && safe >= args.high
        && risk <= args.max_risk;

    let (plain, code) = if auto_merge {
        ("auto_merge".to_string(), EXIT_OK)
    } else if blockers.is_empty() {
        (status.clone(), EXIT_ESCALATE)
    } else {
        (format!("blocked: {}", blockers.join("; ")), EXIT_NEGATIVE)
    };
    let output = PrOutput {
        status,
        status_probability,
        safe_to_auto_merge: safe,
        risk_score: risk,
        auto_merge,
        blockers,
    };
    emit_output(global, &plain, &output)?;
    Ok(code)
}

/// `gh pr view --json` metadata with `gh pr checks --json` results under `checks`.
fn fetch_pr(t: &str) -> Result<Value, String> {
    let fields =
        "title,body,state,isDraft,mergeable,mergeStateStatus,reviewDecision,comments,reviews";
    let mut pr = gh_json(&["pr", "view", t, "--json", fields])?;
    pr["checks"] = match gh(&["pr", "checks", t, "--json", "name,bucket"]) {
        Ok(out) => serde_json::from_str(&out).map_err(|e| format!("invalid checks JSON: {e}"))?,
        Err(e) if e.contains("no checks reported") => Value::Array(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(pr)
}

/// Hard metadata guardrails that always veto auto-merge, regardless of model output.
fn pr_blockers(pr: &Value) -> Vec<String> {
    let s = |k: &str| pr[k].as_str().unwrap_or("");
    let mut blockers = Vec::new();
    match pr["isDraft"].as_bool() {
        Some(false) => {}
        Some(true) => blockers.push("draft".to_string()),
        None => blockers.push("draft status unknown".to_string()),
    }
    if s("state") != "OPEN" {
        blockers.push(format!("state is {}", or_unknown(s("state"))));
    }
    match s("mergeable") {
        "MERGEABLE" => {}
        "CONFLICTING" => blockers.push("merge conflicts".to_string()),
        other => blockers.push(format!("mergeable is {}", or_unknown(other))),
    }
    if !matches!(s("mergeStateStatus"), "CLEAN" | "HAS_HOOKS") {
        let status = or_unknown(s("mergeStateStatus"));
        blockers.push(format!("merge state is {status}"));
    }
    if s("reviewDecision") == "CHANGES_REQUESTED" {
        blockers.push("changes requested".to_string());
    }
    let Some(checks) = pr["checks"].as_array() else {
        blockers.push("checks unknown".to_string());
        return blockers;
    };
    for (label, buckets) in [
        ("failing", &["fail", "cancel"][..]),
        ("pending", &["pending"]),
    ] {
        let names: Vec<&str> = checks
            .iter()
            .filter(|c| buckets.contains(&c["bucket"].as_str().unwrap_or("")))
            .map(|c| c["name"].as_str().unwrap_or("?"))
            .collect();
        if !names.is_empty() {
            blockers.push(format!("{label} checks: {}", names.join(", ")));
        }
    }
    blockers
}

fn or_unknown(s: &str) -> &str {
    if s.is_empty() { "unknown" } else { s }
}

#[derive(Serialize)]
struct ThreadOutput {
    brief: BTreeMap<String, Value>,
}

fn run_thread(global: &GlobalOpts, args: &ThreadArgs) -> Result<i32, String> {
    let thread = match target(args.target.as_deref()) {
        Some(t) if args.pr || t.contains("/pull/") => {
            gh_json(&["pr", "view", t, "--json", "title,body,comments,reviews"])?
        }
        Some(t) => gh_json(&["issue", "view", t, "--json", "title,body,comments"])?,
        None => {
            let raw = read_input(None, global.file.as_ref())?;
            serde_json::from_str(&raw).map_err(|e| format!("expected gh view JSON: {e}"))?
        }
    };
    let all = comments(&thread);
    let client = build_client(global)?;

    // Score every comment in one batched clef-flash call and keep the actionable ones.
    let kept: Vec<(String, String)> = if all.is_empty() {
        Vec::new()
    } else {
        let mut state = String::new();
        let mut questions = BTreeMap::new();
        for (i, (author, body)) in all.iter().enumerate() {
            let _ = write!(state, "[{i}] @{author}:\n{body}\n\n");
            let instructions = format!(
                "Is comment [{i}] actionable feedback (a change request, decision, or blocking \
                 question) rather than bot output, CI noise, or acknowledgement?"
            );
            questions.insert(format!("c{i:04}"), Question::Noul { instructions });
        }
        let req = ClefRequest {
            model: Model::ClefFlash.slug(),
            state,
            questions,
        };
        let (res, _) = client
            .run(Model::ClefFlash, &req)
            .map_err(|e| e.to_string())?;
        let keep = |i: usize| matches!(res.answers.get(&format!("c{i:04}")), Some(Answer::Noul { noul }) if *noul >= ACTIONABLE_MIN);
        all.iter()
            .enumerate()
            .filter(|(i, _)| keep(*i))
            .map(|(_, c)| c.clone())
            .collect()
    };

    let specs = THREAD_FIELDS
        .iter()
        .map(|(name, instructions)| {
            let instructions = Some((*instructions).to_string());
            (
                name.to_string(),
                FieldSpec::List {
                    items: "text".to_string(),
                    instructions,
                },
            )
        })
        .collect();
    let (res, _) = extract(&client, render(&thread, &kept), specs).map_err(|e| e.to_string())?;
    let brief: BTreeMap<String, Value> =
        res.fields.into_iter().map(|(k, v)| (k, v.value)).collect();

    let mut plain = String::new();
    for (name, _) in THREAD_FIELDS {
        let items = brief
            .get(name)
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty());
        if let Some(items) = items {
            let _ = writeln!(plain, "{}:", name.replace('_', " "));
            for item in items {
                let _ = writeln!(
                    plain,
                    "- {}",
                    item.as_str().map_or_else(|| item.to_string(), String::from)
                );
            }
        }
    }
    if plain.is_empty() {
        plain.push_str("(no actionable items)");
    }
    let output = ThreadOutput { brief };
    emit_output(global, plain.trim_end(), &output)?;
    Ok(EXIT_OK)
}

fn criteria(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// The choice for `key` if its calibrated `top_prob` clears `threshold`, plus that probability.
fn gated(
    answers: &BTreeMap<String, Answer>,
    key: &str,
    threshold: f64,
) -> Result<(Option<String>, f64), String> {
    let (choice, probs, _) = extract_choice(answers, key)?;
    let verdict = decide_switch(&choice, &probs, threshold).map_err(|e| e.to_string())?;
    let matched = verdict.decision == SwitchDecision::Match;
    Ok((matched.then_some(choice), verdict.top_prob))
}

fn missing_required(fields: &BTreeMap<String, ExtractedField>, required: &[String]) -> Vec<String> {
    let empty = |v: &Value| {
        v.is_null()
            || v.as_array().is_some_and(Vec::is_empty)
            || v.as_str().is_some_and(|s| s.trim().is_empty())
    };
    required
        .iter()
        .filter(|name| fields.get(*name).is_none_or(|f| empty(&f.value)))
        .cloned()
        .collect()
}

/// Non-empty `(author, body)` pairs from a `gh issue/pr view --json` object's comments and reviews.
fn comments(thread: &Value) -> Vec<(String, String)> {
    ["comments", "reviews"]
        .iter()
        .flat_map(|k| thread[*k].as_array().into_iter().flatten())
        .filter_map(|c| {
            let body = c["body"].as_str()?.trim();
            let author = c["author"]["login"].as_str().unwrap_or("unknown");
            (!body.is_empty()).then(|| (author.to_string(), body.to_string()))
        })
        .collect()
}

fn render(thread: &Value, comments: &[(String, String)]) -> String {
    let title = thread["title"].as_str().unwrap_or("");
    let mut out = format!("# {title}\n\n{}\n", thread["body"].as_str().unwrap_or(""));
    for (author, body) in comments {
        let _ = write!(out, "\n--- @{author}:\n{body}\n");
    }
    out
}

fn render_thread(thread: &Value) -> String {
    render(thread, &comments(thread))
}

fn target(target: Option<&str>) -> Option<&str> {
    target.filter(|t| *t != "-")
}

/// Run `gh`, accepting stdout even on non-zero exit (e.g. `gh pr checks` exits 1/8 with JSON).
fn gh(args: &[&str]) -> Result<String, String> {
    let out = Process::new("gh")
        .args(args)
        .output()
        .map_err(|e| format!("failed to run gh: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() && stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("gh {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(stdout)
}

fn gh_json(args: &[&str]) -> Result<Value, String> {
    serde_json::from_str(&gh(args)?).map_err(|e| format!("invalid JSON from gh: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn clean_pr() -> Value {
        json!({
            "state": "OPEN",
            "isDraft": false,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "APPROVED",
            "checks": [{"name": "test", "bucket": "pass"}, {"name": "lint", "bucket": "skipping"}]
        })
    }

    #[test]
    fn pr_guardrails_block_auto_merge() {
        assert_eq!(pr_blockers(&clean_pr()), Vec::<String>::new());
        let failing =
            json!([{"name": "test", "bucket": "fail"}, {"name": "e2e", "bucket": "cancel"}]);
        let cases = [
            ("isDraft", json!(true), "draft"),
            ("state", json!("MERGED"), "state is MERGED"),
            ("state", Value::Null, "state is unknown"),
            ("isDraft", Value::Null, "draft status unknown"),
            ("mergeable", json!("CONFLICTING"), "merge conflicts"),
            ("mergeable", json!("UNKNOWN"), "mergeable is UNKNOWN"),
            (
                "mergeStateStatus",
                json!("UNSTABLE"),
                "merge state is UNSTABLE",
            ),
            ("mergeStateStatus", json!("DIRTY"), "merge state is DIRTY"),
            ("mergeStateStatus", json!("BEHIND"), "merge state is BEHIND"),
            (
                "reviewDecision",
                json!("CHANGES_REQUESTED"),
                "changes requested",
            ),
            ("checks", failing, "failing checks: test, e2e"),
            (
                "checks",
                json!([{"name": "test", "bucket": "pending"}]),
                "pending checks: test",
            ),
            ("checks", Value::Null, "checks unknown"),
        ];
        for (key, value, expected) in cases {
            let mut pr = clean_pr();
            pr[key] = value;
            assert_eq!(pr_blockers(&pr), vec![expected.to_string()], "{key}");
        }
    }

    #[test]
    fn missing_required_treats_null_and_empty_as_missing() {
        let field = |value| ExtractedField {
            field_type: "text".into(),
            value,
            p_null: None,
            span: None,
            spans: None,
        };
        let fields = BTreeMap::from([
            ("repro".to_string(), field(json!("steps"))),
            ("expected".to_string(), field(Value::Null)),
            ("files".to_string(), field(json!([]))),
        ]);
        let required = ["repro", "expected", "files", "absent"].map(String::from);
        assert_eq!(
            missing_required(&fields, &required),
            ["expected", "files", "absent"]
        );
    }
}
