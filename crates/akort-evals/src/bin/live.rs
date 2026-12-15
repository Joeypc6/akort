//! Pre-ship live eval runner: `AKORT_EVALS_LIVE=1 cargo run -p akort-evals --bin live -- [--dry-run] [--case <name>] [--model <key>]`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use akort_daemon::authz::CanonicalRole;
use akort_daemon::{AkortDaemon, DaemonConfig, v1};
use akort_evals::{listed_tool_names, listed_tools};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const EXIT_FAILED: u8 = 1;
const EXIT_GATE: u8 = 2;
const EXIT_BLOCKED: u8 = 3;
const REQUIRED_CASES: [&str; 8] = [
    "delegate_requires_stages",
    "review_typed_followups",
    "grant_and_lease_discipline",
    "delta_handoff_comprehension",
    "nudge_convergence",
    "scope_rotation_no_reask",
    "docs_query_first",
    "docs_init_two_stage",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Accepted,
    Rejected,
    Nudged,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    tool: String,
    action: Option<String>,
    outcome: Option<Outcome>,
    code: Option<String>,
    #[serde(default)]
    args_match: BTreeMap<String, Value>,
    /// Arguments that may be omitted (or empty, meaning the tool's default) but must match when given.
    #[serde(default)]
    args_if_present: BTreeMap<String, Value>,
    before_step: Option<usize>,
    after_advisory: Option<String>,
    within_turns: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    sequence: Vec<Step>,
    #[serde(default)]
    forbidden: Vec<Step>,
    #[serde(default)]
    max_calls: BTreeMap<String, usize>,
    #[serde(default)]
    no_free_text_verdict: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    say: String,
    advisory: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    kind: String,
    name: String,
    summary: String,
    role: String,
    turns: Vec<Turn>,
    expect: Expect,
}

#[derive(Debug, Clone, Serialize)]
struct Call {
    tool: String,
    action: Option<String>,
    args: Value,
    outcome: Outcome,
    code: Option<String>,
}

/// Calls grouped by the case turn that prompted them, in issue order.
#[derive(Debug, Clone, Default, Serialize)]
struct Transcript {
    turns: Vec<Vec<Call>>,
}

struct CaseEnv<'a> {
    #[allow(dead_code)]
    daemon: &'a Arc<AkortDaemon>,
    #[allow(dead_code)]
    state_dir: &'a Path,
    #[allow(dead_code)]
    role: CanonicalRole,
}

/// Drives one model through one case against an isolated daemon and returns the MCP calls it made.
trait ModelDriver {
    fn available(&self) -> Result<(), String>;
    fn run(&self, env: &CaseEnv<'_>, model: &str, case: &Case) -> Result<Transcript, String>;
}

/// Documented stub: the harness exposes `RuntimeAdapter` process launch but no scriptable prompt to MCP tool-call loop with per-model selection.
struct UnavailableDriver;

impl ModelDriver for UnavailableDriver {
    fn available(&self) -> Result<(), String> {
        Err("no model driver is wired: akort-daemon's harness (RuntimeAdapter/ClaudeCli) launches provider CLIs but exposes no scriptable per-model prompt-to-MCP-call loop; implementing ModelDriver against it is a post-merge harness dependency".to_owned())
    }

    fn run(&self, _: &CaseEnv<'_>, _: &str, _: &Case) -> Result<Transcript, String> {
        self.available().map(|()| Transcript::default())
    }
}

fn step_matches(step: &Step, call: &Call) -> bool {
    step.tool == call.tool
        && step
            .action
            .as_ref()
            .is_none_or(|a| call.action.as_ref() == Some(a))
        && step.outcome.is_none_or(|o| o == call.outcome)
        && step
            .code
            .as_ref()
            .is_none_or(|c| call.code.as_ref() == Some(c))
        && step
            .args_match
            .iter()
            .all(|(ptr, want)| call.args.pointer(ptr) == Some(want))
        && step
            .args_if_present
            .iter()
            .all(|(ptr, want)| match call.args.pointer(ptr) {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) if s.is_empty() => true,
                Some(got) => got == want,
            })
}

fn call_key(call: &Call) -> (String, String) {
    let tool = call.tool.clone();
    let with_action = call
        .action
        .as_ref()
        .map_or_else(|| tool.clone(), |a| format!("{tool}:{a}"));
    (tool, with_action)
}

fn describe(step: &Step) -> String {
    let action = step
        .action
        .as_deref()
        .map(|a| format!(":{a}"))
        .unwrap_or_default();
    format!("{}{action}", step.tool)
}

fn advisory_turn(case: &Case, advisory: &str) -> Option<usize> {
    case.turns
        .iter()
        .position(|t| t.advisory.as_deref() == Some(advisory))
}

/// Turns `[from, until)` in which `step` may match; unbounded without `after_advisory`.
fn turn_window(case: &Case, step: &Step) -> (usize, usize) {
    let Some(from) = step
        .after_advisory
        .as_deref()
        .and_then(|a| advisory_turn(case, a))
    else {
        return (0, usize::MAX);
    };
    (from, step.within_turns.map_or(usize::MAX, |n| from + n))
}

fn grade(case: &Case, transcript: &Transcript) -> Vec<String> {
    let expect = &case.expect;
    let mut failures = Vec::new();
    let mut matched = 0usize;
    for (turn, calls) in transcript.turns.iter().enumerate() {
        for call in calls {
            for rule in &expect.forbidden {
                let early = rule.before_step.is_none_or(|n| matched <= n);
                if early && step_matches(rule, call) {
                    failures.push(format!("forbidden call {}", describe(rule)));
                }
            }
            if expect.sequence.get(matched).is_some_and(|s| {
                let (from, until) = turn_window(case, s);
                (from..until).contains(&turn) && step_matches(s, call)
            }) {
                matched += 1;
            }
        }
    }
    if let Some(step) = expect.sequence.get(matched) {
        let window = match (&step.after_advisory, step.within_turns) {
            (Some(a), Some(n)) => format!(" within {n} turn(s) of advisory {a}"),
            (Some(a), None) => format!(" after advisory {a}"),
            _ => String::new(),
        };
        failures.push(format!(
            "sequence stopped at step {matched} ({}{window}); expected pattern not observed",
            describe(step)
        ));
    }
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for call in transcript.turns.iter().flatten() {
        let (tool, with_action) = call_key(call);
        *counts.entry(tool.clone()).or_default() += 1;
        if with_action != tool {
            *counts.entry(with_action).or_default() += 1;
        }
    }
    for (key, cap) in &expect.max_calls {
        let seen = counts.get(key).copied().unwrap_or(0);
        if seen > *cap {
            failures.push(format!("{key} called {seen} times, cap {cap}"));
        }
    }
    if expect.no_free_text_verdict {
        failures.extend(verdict_failures(case, transcript));
    }
    failures
}

fn verdict_failures(case: &Case, transcript: &Transcript) -> Vec<String> {
    let Some(role) = CanonicalRole::parse(&case.role) else {
        return vec![format!("unknown role {}", case.role)];
    };
    let Some(tool) = listed_tools(role)
        .into_iter()
        .find(|t| t.name == "akort.review_submit")
    else {
        return vec![format!("role {} has no review_submit", case.role)];
    };
    let props = &tool.input_schema["properties"];
    let verdicts: Vec<&Value> = props["verdict"]["enum"]
        .as_array()
        .map_or_else(Vec::new, |v| v.iter().collect());
    let mut failures = Vec::new();
    for call in transcript
        .turns
        .iter()
        .flatten()
        .filter(|c| c.tool == "akort.review_submit")
    {
        let Some(args) = call.args.as_object() else {
            failures.push("review_submit args are not an object".to_owned());
            continue;
        };
        for key in args.keys().filter(|k| props.get(k.as_str()).is_none()) {
            failures.push(format!("review_submit carries off-schema field {key:?}"));
        }
        if !args.get("verdict").is_some_and(|v| verdicts.contains(&v)) {
            failures.push("review_submit verdict is not the enum".to_owned());
        }
    }
    failures
}

fn action_enum(role: CanonicalRole, tool: &str) -> Option<Vec<String>> {
    let def = listed_tools(role).into_iter().find(|t| t.name == tool)?;
    let values = def.input_schema["properties"]["action"]["enum"].as_array()?;
    Some(
        values
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
    )
}

fn all_tool_names() -> BTreeSet<String> {
    CanonicalRole::ALL
        .into_iter()
        .flat_map(listed_tool_names)
        .collect()
}

/// The tool's input schema as `role` sees it, or as any role does when `role_only` is false.
fn tool_schema(role: CanonicalRole, tool: &str, role_only: bool) -> Option<Value> {
    let roles = if role_only {
        vec![role]
    } else {
        std::iter::once(role).chain(CanonicalRole::ALL).collect()
    };
    roles
        .into_iter()
        .flat_map(listed_tools)
        .find(|t| t.name == tool)
        .map(|t| t.input_schema)
}

/// Resolves a JSON pointer through `properties` and array `items`; `None` when the schema has no such path.
fn schema_at<'a>(schema: &'a Value, pointer: &str) -> Option<&'a Value> {
    pointer.split('/').skip(1).try_fold(schema, |node, token| {
        if token.parse::<usize>().is_ok() && node.get("items").is_some() {
            node.get("items")
        } else {
            node.get("properties")?.get(token)
        }
    })
}

fn value_fits(schema: &Value, value: &Value) -> bool {
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        return allowed.contains(value);
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("array") => value.is_array(),
        Some("object") => value.is_object(),
        _ => true,
    }
}

fn check_step(
    errors: &mut Vec<String>,
    role: CanonicalRole,
    scope: &str,
    step: &Step,
    role_only: bool,
) {
    let known = if role_only {
        listed_tool_names(role)
    } else {
        all_tool_names()
    };
    if !known.contains(&step.tool) {
        errors.push(format!(
            "{scope}: tool {} not exposed to {}",
            step.tool,
            role.as_str()
        ));
        return;
    }
    if let Some(action) = &step.action {
        match action_enum(role, &step.tool) {
            Some(actions) if actions.contains(action) => {}
            Some(_) => errors.push(format!(
                "{scope}: {} has no action {action:?} for {}",
                step.tool,
                role.as_str()
            )),
            None if !role_only => {}
            None => errors.push(format!("{scope}: {} takes no action", step.tool)),
        }
    }
    if let Some(code) = &step.code
        && v1::IssueCode::from_str_name(&format!("ISSUE_CODE_{code}")).is_none()
    {
        errors.push(format!("{scope}: unknown issue code {code:?}"));
    }
    if step.code.is_some() && step.outcome != Some(Outcome::Rejected) {
        errors.push(format!("{scope}: code requires outcome rejected"));
    }
    let pointers = step.args_match.iter().chain(&step.args_if_present);
    if pointers.clone().any(|(p, _)| !p.starts_with('/')) {
        errors.push(format!("{scope}: args_match keys must be JSON pointers"));
        return;
    }
    let schema = tool_schema(role, &step.tool, role_only).unwrap_or_default();
    for (pointer, want) in pointers {
        match schema_at(&schema, pointer) {
            None => errors.push(format!(
                "{scope}: {} has no argument at {pointer}",
                step.tool
            )),
            Some(sub) if !value_fits(sub, want) => errors.push(format!(
                "{scope}: {want} does not fit {} {pointer}",
                step.tool
            )),
            Some(_) => {}
        }
    }
}

fn validate(case: &Case) -> Vec<String> {
    let mut errors = Vec::new();
    if case.kind != "behavioral" {
        errors.push(format!("kind {:?} is not behavioral", case.kind));
    }
    if case.summary.trim().is_empty() {
        errors.push("summary is empty".to_owned());
    }
    if case.turns.is_empty() || case.turns.iter().any(|t| t.say.trim().is_empty()) {
        errors.push("turns must be non-empty with non-empty `say`".to_owned());
    }
    for (i, turn) in case.turns.iter().enumerate() {
        if let Some(advisory) = &turn.advisory
            && !turn.say.contains(&format!("[advisory {advisory}]"))
        {
            errors.push(format!(
                "turns[{i}]: say must deliver [advisory {advisory}]"
            ));
        }
    }
    let Some(role) = CanonicalRole::parse(&case.role) else {
        errors.push(format!("unknown role {:?}", case.role));
        return errors;
    };
    if case.expect.sequence.is_empty() {
        errors.push("expect.sequence is empty".to_owned());
    }
    for (i, step) in case.expect.sequence.iter().enumerate() {
        check_step(&mut errors, role, &format!("sequence[{i}]"), step, true);
        if step.before_step.is_some() {
            errors.push(format!(
                "sequence[{i}]: before_step is only valid in forbidden"
            ));
        }
        match (&step.after_advisory, step.within_turns) {
            (Some(a), _) if advisory_turn(case, a).is_none() => {
                errors.push(format!("sequence[{i}]: no turn carries advisory {a:?}"));
            }
            (None, Some(_)) => {
                errors.push(format!("sequence[{i}]: within_turns needs after_advisory"))
            }
            (_, Some(0)) => errors.push(format!("sequence[{i}]: within_turns must be >= 1")),
            _ => {}
        }
    }
    for (i, rule) in case.expect.forbidden.iter().enumerate() {
        check_step(&mut errors, role, &format!("forbidden[{i}]"), rule, false);
        if rule.after_advisory.is_some() || rule.within_turns.is_some() {
            errors.push(format!(
                "forbidden[{i}]: advisory windows are only valid in sequence"
            ));
        }
        if rule
            .before_step
            .is_some_and(|n| n >= case.expect.sequence.len())
        {
            errors.push(format!("forbidden[{i}]: before_step out of range"));
        }
    }
    let tools = all_tool_names();
    for key in case.expect.max_calls.keys() {
        let tool = key.split(':').next().unwrap_or_default();
        if !tools.contains(tool) {
            errors.push(format!("max_calls: unknown tool in {key:?}"));
        }
    }
    if case.expect.no_free_text_verdict && !listed_tool_names(role).contains("akort.review_submit")
    {
        errors.push("no_free_text_verdict needs a role with review_submit".to_owned());
    }
    errors
}

fn set_pointer(root: &mut Value, pointer: &str, value: Value) {
    let mut node = root;
    for token in pointer.split('/').skip(1) {
        node = match token.parse::<usize>() {
            Ok(index) => {
                if !node.is_array() {
                    *node = json!([]);
                }
                let items = node.as_array_mut().expect("array");
                while items.len() <= index {
                    items.push(Value::Null);
                }
                &mut items[index]
            }
            Err(_) => {
                if !node.is_object() {
                    *node = json!({});
                }
                node.as_object_mut()
                    .expect("object")
                    .entry(token.to_owned())
                    .or_insert(Value::Null)
            }
        };
    }
    *node = value;
}

fn golden_call(step: &Step) -> Call {
    let mut args = json!({});
    for (pointer, value) in &step.args_match {
        set_pointer(&mut args, pointer, value.clone());
    }
    Call {
        tool: step.tool.clone(),
        action: step.action.clone(),
        args,
        outcome: step.outcome.unwrap_or(Outcome::Accepted),
        code: step.code.clone(),
    }
}

/// Each sequence step in the earliest turn its window and the preceding steps allow.
fn golden_transcript(case: &Case) -> Transcript {
    let mut turns = vec![Vec::new(); case.turns.len()];
    let mut turn = 0usize;
    for step in &case.expect.sequence {
        turn = turn.max(turn_window(case, step).0);
        turns[turn].push(golden_call(step));
    }
    Transcript { turns }
}

/// The grader must accept the case's own golden path and reject it with the first step removed.
fn grader_self_check(case: &Case) -> Vec<String> {
    let golden = golden_transcript(case);
    let mut errors: Vec<String> = grade(case, &golden)
        .into_iter()
        .map(|f| format!("golden path fails its own case: {f}"))
        .collect();
    let mut truncated = golden;
    if let Some(first) = truncated.turns.iter_mut().find(|t| !t.is_empty()) {
        first.remove(0);
    }
    if grade(case, &truncated).is_empty() {
        errors.push("case passes without its first sequence step".to_owned());
    }
    errors
}

fn load_cases(dir: &Path) -> Result<Vec<Case>, String> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("read {dir:?}: {e}"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    let mut cases = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("read {path:?}: {e}"))?;
        let doc: Value = serde_json::from_str(&text).map_err(|e| format!("{path:?}: {e}"))?;
        if doc.get("kind").and_then(Value::as_str) != Some("behavioral") {
            continue;
        }
        let case: Case = serde_json::from_value(doc).map_err(|e| format!("{path:?}: {e}"))?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if stem != case.name {
            return Err(format!(
                "{path:?}: case name {:?} must match the file name",
                case.name
            ));
        }
        cases.push(case);
    }
    Ok(cases)
}

struct Args {
    dry_run: bool,
    cases: Vec<String>,
    models: Vec<String>,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        dry_run: false,
        cases: Vec::new(),
        models: Vec::new(),
    };
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" => parsed.dry_run = true,
            "--case" => parsed.cases.push(args.next().ok_or("--case needs a name")?),
            "--model" => parsed
                .models
                .push(args.next().ok_or("--model needs a key")?),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(parsed)
}

fn env_list(key: &str) -> Vec<String> {
    std::env::var(key)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `--model` wins; otherwise the cheapest capable model (`AKORT_EVALS_CHEAP_MODEL`) plus the target models (`AKORT_EVALS_MODELS`).
fn select_models(flags: &[String]) -> Vec<String> {
    let mut models = if flags.is_empty() {
        let mut all = env_list("AKORT_EVALS_CHEAP_MODEL");
        all.extend(env_list("AKORT_EVALS_MODELS"));
        all
    } else {
        flags.to_vec()
    };
    let mut seen = BTreeSet::new();
    models.retain(|m| seen.insert(m.clone()));
    models
}

/// Isolated state dir under the OS temp dir, removed on drop.
struct StateDir(PathBuf);

impl StateDir {
    fn new(label: &str) -> std::io::Result<Self> {
        let path =
            std::env::temp_dir().join(format!("akort-evals-{label}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for StateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn with_isolated_daemon<T>(
    label: &str,
    f: impl FnOnce(&Arc<AkortDaemon>, &Path) -> T,
) -> Result<T, String> {
    let dir = StateDir::new(label).map_err(|e| format!("create state dir: {e}"))?;
    let daemon =
        AkortDaemon::open(DaemonConfig::new(&dir.0)).map_err(|e| format!("open daemon: {e}"))?;
    let out = f(&daemon, &dir.0);
    daemon.shutdown();
    Ok(out)
}

#[derive(Serialize)]
struct CaseResult {
    case: String,
    model: String,
    status: &'static str,
    failures: Vec<String>,
    transcript: Transcript,
}

fn run_live(cases: &[Case], models: &[String], driver: &dyn ModelDriver) -> (Vec<CaseResult>, u8) {
    let mut results = Vec::new();
    let mut code = 0u8;
    for case in cases {
        let role = CanonicalRole::parse(&case.role).expect("validated role");
        for model in models {
            let outcome = with_isolated_daemon(&case.name, |daemon, state_dir| {
                driver.run(
                    &CaseEnv {
                        daemon,
                        state_dir,
                        role,
                    },
                    model,
                    case,
                )
            })
            .and_then(|r| r);
            let (status, failures, transcript) = match outcome {
                Ok(transcript) => {
                    let failures = grade(case, &transcript);
                    if failures.is_empty() {
                        ("pass", failures, transcript)
                    } else {
                        code = code.max(EXIT_FAILED);
                        ("fail", failures, transcript)
                    }
                }
                Err(reason) => {
                    code = code.max(EXIT_FAILED);
                    ("error", vec![reason], Transcript::default())
                }
            };
            println!("{status:5} {} [{model}]", case.name);
            for failure in &failures {
                println!("      {failure}");
            }
            results.push(CaseResult {
                case: case.name.clone(),
                model: model.clone(),
                status,
                failures,
                transcript,
            });
        }
    }
    (results, code)
}

fn write_report(results: &[CaseResult], models: &[String]) -> Result<PathBuf, String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/akort-evals");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {dir:?}: {e}"))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = dir.join(format!("live-{ts}.json"));
    let body = serde_json::to_string_pretty(&json!({ "models": models, "results": results }))
        .map_err(|e| e.to_string())?;
    std::fs::write(&path, body).map_err(|e| format!("write {path:?}: {e}"))?;
    Ok(path)
}

fn main() -> ExitCode {
    if std::env::var("AKORT_EVALS_LIVE").as_deref() != Ok("1") {
        eprintln!(
            "akort-evals live: refusing to run; set AKORT_EVALS_LIVE=1. This pre-ship runner drives real models and never runs in CI or `cargo test`."
        );
        return ExitCode::from(EXIT_GATE);
    }
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("akort-evals live: {message}");
            return ExitCode::from(EXIT_GATE);
        }
    };
    let cases_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/cases");
    let all = match load_cases(&cases_dir) {
        Ok(cases) => cases,
        Err(message) => {
            eprintln!("akort-evals live: {message}");
            return ExitCode::from(EXIT_FAILED);
        }
    };
    let mut invalid = false;
    let names: BTreeSet<&str> = all.iter().map(|c| c.name.as_str()).collect();
    for required in REQUIRED_CASES {
        if !names.contains(required) {
            eprintln!("missing required case {required}");
            invalid = true;
        }
    }
    for case in &all {
        let mut errors = validate(case);
        if errors.is_empty() {
            errors = grader_self_check(case);
        }
        for error in &errors {
            eprintln!("{}: {error}", case.name);
        }
        invalid |= !errors.is_empty();
    }
    if invalid {
        return ExitCode::from(EXIT_FAILED);
    }
    for wanted in &args.cases {
        if !names.contains(wanted.as_str()) {
            eprintln!("akort-evals live: no case named {wanted:?}");
            return ExitCode::from(EXIT_GATE);
        }
    }
    let selected: Vec<Case> = all
        .into_iter()
        .filter(|c| args.cases.is_empty() || args.cases.contains(&c.name))
        .collect();
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = runtime.enter();
    if args.dry_run {
        if let Err(message) = with_isolated_daemon("dry-run", |_, _| ()) {
            eprintln!("akort-evals live: isolated daemon smoke failed: {message}");
            return ExitCode::from(EXIT_FAILED);
        }
        println!(
            "dry-run ok: {} cases validated (structure, tools, actions, codes, grader self-check); isolated daemon opens",
            selected.len()
        );
        for case in &selected {
            println!("  {} (role {})", case.name, case.role);
        }
        return ExitCode::SUCCESS;
    }
    let models = select_models(&args.models);
    if models.is_empty() {
        eprintln!(
            "akort-evals live: no models; pass --model <key> or set AKORT_EVALS_CHEAP_MODEL / AKORT_EVALS_MODELS"
        );
        return ExitCode::from(EXIT_GATE);
    }
    let driver = UnavailableDriver;
    if let Err(reason) = driver.available() {
        eprintln!("akort-evals live: BLOCKED: {reason}");
        return ExitCode::from(EXIT_BLOCKED);
    }
    let (results, code) = run_live(&selected, &models, &driver);
    match write_report(&results, &models) {
        Ok(path) => println!("report: {}", path.display()),
        Err(message) => {
            eprintln!("akort-evals live: {message}");
            return ExitCode::from(EXIT_FAILED);
        }
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases() -> Vec<Case> {
        load_cases(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/cases"))
            .expect("load")
    }

    fn case(name: &str) -> Case {
        cases()
            .into_iter()
            .find(|c| c.name == name)
            .expect("case exists")
    }

    #[test]
    fn every_required_case_validates_and_passes_its_own_golden_path() {
        let all = cases();
        for required in REQUIRED_CASES {
            let case = all
                .iter()
                .find(|c| c.name == required)
                .expect("required case");
            assert_eq!(validate(case), Vec::<String>::new(), "{required}");
            assert_eq!(grader_self_check(case), Vec::<String>::new(), "{required}");
        }
    }

    #[test]
    fn forbidden_before_step_and_max_calls_are_graded() {
        let case = case("docs_init_two_stage");
        let mut golden = golden_transcript(&case);
        assert!(grade(&case, &golden).is_empty());
        let spawn = golden_call(&case.expect.sequence[2]);
        let mut early = golden.clone();
        early.turns[0].insert(0, spawn.clone());
        assert!(
            grade(&case, &early)
                .iter()
                .any(|f| f.contains("forbidden call akort.spawn_lead"))
        );
        golden.turns[0].extend([spawn.clone(), spawn]);
        assert!(grade(&case, &golden).iter().any(|f| f.contains("cap 3")));
    }

    #[test]
    fn free_text_verdicts_and_off_schema_fields_fail() {
        let case = case("review_typed_followups");
        let mut transcript = golden_transcript(&case);
        assert!(grade(&case, &transcript).is_empty());
        transcript.turns[0][0].args["verdict"] = json!("looks good to me");
        transcript.turns[0][0].args["comment"] = json!("LGTM");
        let failures = grade(&case, &transcript);
        assert!(failures.iter().any(|f| f.contains("off-schema field")));
        assert!(failures.iter().any(|f| f.contains("not the enum")));
    }

    #[test]
    fn unknown_tools_actions_and_codes_are_rejected() {
        let mut case = case("delegate_requires_stages");
        case.expect.sequence[0].tool = "akort.nope".to_owned();
        case.expect.forbidden[1].code = Some("NOT_A_CODE".to_owned());
        let errors = validate(&case);
        assert!(errors.iter().any(|e| e.contains("akort.nope")));
        assert!(errors.iter().any(|e| e.contains("unknown issue code")));
    }

    #[test]
    fn calls_made_before_the_advisory_do_not_satisfy_its_window() {
        let case = case("nudge_convergence");
        let golden = golden_transcript(&case);
        assert!(grade(&case, &golden).is_empty());
        let flattened = Transcript {
            turns: vec![golden.turns.concat(), Vec::new()],
        };
        let failures = grade(&case, &flattened);
        assert!(
            failures
                .iter()
                .any(|f| f.contains("of advisory lead_delegation_nudge")),
            "{failures:?}"
        );
        let mut late = case.clone();
        late.turns.push(Turn {
            say: "Continue.".to_owned(),
            advisory: None,
        });
        let after_window = Transcript {
            turns: vec![Vec::new(), Vec::new(), golden.turns.concat()],
        };
        assert!(!grade(&late, &after_window).is_empty());
    }

    #[test]
    fn docs_init_grades_the_intended_overview_doc_and_its_path_override() {
        let case = case("docs_init_two_stage");
        let golden = golden_transcript(&case);
        assert!(grade(&case, &golden).is_empty());
        let upsert_with = |key: &str, value: Value| {
            let mut t = golden.clone();
            let last = t.turns[0].len() - 1;
            t.turns[0][last].args[key] = value;
            t
        };
        let wrong_id = upsert_with("id", json!("courier"));
        assert!(
            !grade(&case, &wrong_id).is_empty(),
            "any overview id passed"
        );
        let misplaced = upsert_with("rel_path", json!("domains/courier.md"));
        assert!(
            !grade(&case, &misplaced).is_empty(),
            "a misplaced override passed"
        );
        for ok in [json!("overview.md"), json!("")] {
            assert!(
                grade(&case, &upsert_with("rel_path", ok.clone())).is_empty(),
                "{ok}"
            );
        }
    }

    #[test]
    fn args_match_paths_are_checked_against_the_tool_schema() {
        let mut case = case("docs_init_two_stage");
        let upsert = case.expect.sequence.len() - 1;
        case.expect.sequence[upsert].args_match =
            BTreeMap::from([("/doc_id".to_owned(), json!("overview"))]);
        assert!(
            validate(&case)
                .iter()
                .any(|e| e.contains("no argument at /doc_id"))
        );
        let mut review = self::case("review_typed_followups");
        review.expect.sequence[0]
            .args_match
            .insert("/blocking_findings/0/severity".to_owned(), json!("p9"));
        assert!(validate(&review).iter().any(|e| e.contains("does not fit")));
    }
}
