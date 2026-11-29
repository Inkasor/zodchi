use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CODEX: &str = "plugins/codex/skills/zodchi-flow/SKILL.md";
const CLAUDE: &str = "plugins/claude-code/core/skills/zodchi-flow/SKILL.md";
const MATH: &str = "src/math.mjs";
const START: &str = "zodchi flow code-package --args \"<args-file>\"";
const RESUME: &str = "zodchi flow code-package --resume <run-id>";
const RERUN: &str = "zodchi flow code-package --resume <run-id> --rerun \"<step>\"";
const FIELDS: &[&str] = &[
    "verdict",
    "approved",
    "openFindings",
    "verifiedBy",
    "verification",
    "rounds",
    "models",
    "runId",
    "journal",
];
const STOP_FIELDS: &[&str] = &[
    "refused",
    "stoppedAt",
    "next",
    "question",
    "questions",
    "infra",
];
const STEPS: &[&str] = &["write", "review 1"];

macro_rules! check {
    ($world:expr, $message:expr, $condition:expr $(,)?) => {{
        let passed = $condition;
        $world.assertion(($message).into(), passed)
    }};
}

struct Reply {
    code: i32,
    out: String,
    err: String,
    json: Value,
}

impl Reply {
    fn new(code: i32, out: String, err: String) -> Self {
        let json = serde_json::from_str(&out).unwrap_or(Value::Null);
        Self {
            code,
            out,
            err,
            json,
        }
    }
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("fixture path must be UTF-8")
}

fn same_path(left: &Path, right: &Path) -> bool {
    let left = real_path(left).unwrap_or_else(|_| left.to_owned());
    let right = real_path(right).unwrap_or_else(|_| right.to_owned());
    if cfg!(windows) {
        path_text(&left).to_lowercase() == path_text(&right).to_lowercase()
    } else {
        left == right
    }
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("missing text field {key}")))
}

fn rows(value: &Value) -> io::Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other("expected a JSON array"))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn invoke(
    w: &mut World,
    exe: &Path,
    cwd: &Path,
    argv: &[&str],
    env: &[(&str, &str)],
) -> io::Result<Reply> {
    let args = argv.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let (code, out, err) = w.command_with_env(exe, &args, cwd, env)?;
    Ok(Reply::new(code, out, err))
}

fn package(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> io::Result<Reply> {
    let mut argv = vec!["flow", "code-package"];
    argv.extend_from_slice(args);
    invoke(w, exe, &f.repo, &argv, env)
}

fn flow(w: &mut World, f: &FlowWorld, exe: &Path, args: &[&str]) -> io::Result<Reply> {
    let mut argv = vec!["flow"];
    argv.extend_from_slice(args);
    invoke(w, exe, &f.repo, &argv, &[])
}

fn evidence(value: &Value) -> io::Result<Vec<Value>> {
    Ok(rows(value)?
        .iter()
        .map(|row| json!([row["source"], row["exitCode"]]))
        .collect())
}

fn sources(value: &Value) -> io::Result<Vec<&Value>> {
    Ok(rows(value)?.iter().map(|row| &row["source"]).collect())
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|s| s.contains(text))
}

fn has(value: &Value, key: &str) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.contains_key(key))
}

fn claim(f: &FlowWorld) -> io::Result<Value> {
    Ok(f.claim()?.unwrap_or(Value::Null))
}

fn turns(f: &FlowWorld) -> io::Result<Vec<Value>> {
    FlowWorld::journal(&f.codex.join("fake-turns.jsonl"))
}

fn events(result: &Value) -> io::Result<Vec<Value>> {
    FlowWorld::journal(&Path::new(field(result, "journal")?).join("events.jsonl"))
}

fn approve(f: &FlowWorld) -> io::Result<()> {
    f.answer(
        "write",
        &FlowWorld::patch(
            vec![f.modify_from(MATH, STUB, FIXED)?],
            "clamp keeps x in range",
        ),
    )?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))
}

struct Skill {
    rel: &'static str,
    name: String,
    description: String,
    body: String,
    lines: Vec<String>,
    brief: String,
    example: Value,
}

fn read_skill(root: &Path, rel: &'static str) -> io::Result<Skill> {
    let text = fs::read_to_string(root.join(rel))?.replace("\r\n", "\n");
    let malformed = || io::Error::other(format!("missing front matter or fenced example in {rel}"));
    let (front, body) = text
        .strip_prefix("---\n")
        .and_then(|text| text.split_once("\n---\n"))
        .ok_or_else(malformed)?;
    let front: BTreeMap<_, _> = front
        .lines()
        .filter_map(|line| line.split_once(':'))
        .collect();
    let mut lines = Vec::new();
    let mut brief = None;
    let mut example = None;
    let mut source = body.split_inclusive('\n');
    let fence = "\x60\x60\x60";
    while let Some(line) = source.next() {
        let Some(lang) = line.trim_end_matches('\n').strip_prefix(fence) else {
            continue;
        };
        let block: String = source
            .by_ref()
            .take_while(|line| line.trim_end_matches('\n') != fence)
            .collect();
        match lang {
            "sh" => lines.extend(
                block
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_owned),
            ),
            "markdown" if brief.is_none() => brief = Some(block),
            "json" if example.is_none() => example = Some(serde_json::from_str::<Value>(&block)?),
            _ => {}
        }
    }
    Ok(Skill {
        rel,
        name: front.get("name").unwrap_or(&"").trim().to_owned(),
        description: front.get("description").unwrap_or(&"").trim().to_owned(),
        body: body.to_owned(),
        lines,
        brief: brief.ok_or_else(malformed)?,
        example: example.ok_or_else(malformed)?,
    })
}

fn skill_args(
    w: &mut World,
    f: &FlowWorld,
    skill: &Skill,
    overrides: &Value,
) -> io::Result<PathBuf> {
    let sections = [
        "Goal",
        "Files",
        "Done",
        "Checks",
        "Verify",
        "Review boundary",
    ];
    check!(
        w,
        "the brief template starts with its title",
        skill.brief.starts_with("# Brief: ")
    )?;
    let names = skill
        .brief
        .split("\n## ")
        .skip(1)
        .map(|section| section.lines().next().unwrap_or("").trim())
        .collect::<Vec<_>>();
    check!(
        w,
        "the brief template has the sections the doc names, the review boundary last",
        names == sections
    )?;
    let dir = f.repo.join(".agent-tmp").join("flow").join("two words");
    fs::create_dir_all(&dir)?;
    let brief = dir.join("clamp-brief.md");
    fs::write(
        &brief,
        concat!(
            "# Brief: clamp\n\n",
            "## Goal\nMake clamp(x, lo, hi) keep x between lo and hi.\n\n",
            "## Files\n- src/math.mjs\n\n",
            "## Done\nnode test/math.test.mjs passes.\n\n",
            "## Checks\n- node test/math.test.mjs: clamp stays in range\n\n",
            "## Verify\n- node smoke.mjs\n\n",
            "## Review boundary\nImportant: a clamp that lets a value out of its range.\n",
            "Out of scope: a second run started at the same instant by the same person.\n",
        ),
    )?;
    let mut args = skill
        .example
        .as_object()
        .cloned()
        .ok_or_else(|| io::Error::other("skill args example is not an object"))?;
    let defaults = json!({"label":"clamp","brief":brief,"repo":f.repo,"files":[MATH],
        "checks":["node test/math.test.mjs"],"verify":["node smoke.mjs"]});
    args.extend(defaults.as_object().unwrap().clone());
    args.extend(
        overrides
            .as_object()
            .ok_or_else(|| io::Error::other("invalid fixture overrides"))?
            .clone(),
    );
    let file = dir.join("clamp-args.json");
    fs::write(&file, serde_json::to_vec_pretty(&args)?)?;
    check!(
        w,
        "the brief and the args are in the ignored .agent-tmp/: the work tree is clean",
        git(&f.repo, &["status", "--porcelain"])?.is_empty()
    )?;
    check!(
        w,
        "the args file is at a path with a space in it",
        path_text(&file).contains(' ')
    )?;
    Ok(file)
}

fn find_bash() -> io::Result<PathBuf> {
    if !cfg!(windows) {
        return Ok(PathBuf::from("bash"));
    }
    let output = Command::new("git").arg("--exec-path").output()?;
    if output.status.code() == Some(-1073741502) {
        return Err(io::Error::other("git --exec-path: STATUS_DLL_INIT_FAILED"));
    }
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git --exec-path failed: {}",
            output.status
        )));
    }
    let exec = String::from_utf8_lossy(&output.stdout);
    for dir in Path::new(exec.trim()).ancestors() {
        if dir.parent().is_none() || dir.as_os_str().is_empty() {
            break;
        }
        for relative in ["bin/bash.exe", "usr/bin/bash.exe"] {
            let candidate = dir.join(relative);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no bash of Git for Windows found",
    ))
}

fn by_shell(
    w: &mut World,
    exe: &Path,
    bash: &Path,
    skill: &Skill,
    shape: &str,
    placeholder: &str,
    value: &str,
    env: &[(&str, &str)],
) -> io::Result<Reply> {
    let command = skill
        .lines
        .iter()
        .find(|line| *line == shape)
        .and_then(|line| line.strip_prefix("zodchi "))
        .ok_or_else(|| io::Error::other(format!("{} has no command line {shape}", skill.rel)))?;
    let command = format!(
        "\"$ZODCHI_BIN\" {}",
        command.replace(placeholder, &value.replace('\\', "/"))
    );
    let cwd = w.dir.clone();
    let mut env = env.to_vec();
    env.push(("ZODCHI_BIN", path_text(exe)));
    invoke(w, bash, &cwd, &["-c", &command], &env)
}

fn start_by_skill(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    bash: &Path,
    skill: &Skill,
    overrides: &Value,
    env: &[(&str, &str)],
) -> io::Result<Reply> {
    let file = skill_args(w, f, skill, overrides)?;
    by_shell(
        w,
        exe,
        bash,
        skill,
        START,
        "<args-file>",
        path_text(&file),
        env,
    )
}

fn run_id_of(w: &World, f: &FlowWorld) -> io::Result<Option<String>> {
    let mut entries = fs::read_dir(w.zhome.join("flows"))?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries.into_iter().rev() {
        let file = entry.path().join("run.json");
        if !file.try_exists()? {
            continue;
        }
        let run = read_json(&file)?;
        if same_path(Path::new(field(&run, "repo")?), &f.repo)
            && run["inputs"]["args"]["label"] == "clamp"
        {
            return Ok(Some(entry.file_name().to_string_lossy().into_owned()));
        }
    }
    Ok(None)
}

fn valid_run_id(id: &str) -> bool {
    let parts: Vec<_> = id.split('-').collect();
    parts.len() == 3
        && parts[0].len() == 8
        && parts[1].len() == 6
        && parts[2].len() == 6
        && parts[..2]
            .iter()
            .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
        && parts[2]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn read_like_skill(
    w: &mut World,
    f: &FlowWorld,
    o: &mut Observations,
    skill: &Skill,
    res: &Reply,
) -> io::Result<()> {
    let r = &res.json;
    check!(
        w,
        "the run ends approved, exit 0",
        res.code == 0 && r["verdict"] == "approved" && r["approved"] == true
    )?;
    for k in FIELDS {
        check!(
            w,
            format!("the skill names {k} and the result has it"),
            has(r, k) && skill.body.contains(&format!("\x60{k}\x60"))
        )?;
    }
    check!(
        w,
        "the result is the engine's code-package result",
        r["workflow"] == "code-package" && r["mode"] == "expert"
    )?;
    let saved = read_json(&Path::new(field(r, "journal")?).join("result.json"))?;
    observe(w, o, "savedRunId", saved["runId"].clone());
    check!(
        w,
        "result.json in the journal folder is this run's result",
        saved["runId"] == r["runId"]
    )?;
    let mut commits = f.commits()?;
    let files = git(&f.repo, &["show", "--name-only", "--format=", "HEAD"])?;
    observe(w, o, "committedFiles", json!(files));
    check!(
        w,
        "one commit on top of the base, the claimed file only",
        commits.len() == 1 && files == MATH
    )?;
    check!(
        w,
        "the skill reports commits from rounds[].commit.commit",
        skill.body.contains("\x60rounds[].commit.commit\x60")
            && !skill.body.contains("git log <base>")
    )?;
    commits.reverse();
    observe(w, o, "commits", json!(commits));
    let round_commits: Vec<_> = rows(&r["rounds"])?
        .iter()
        .map(|round| &round["commit"]["commit"])
        .collect();
    check!(
        w,
        "the commit ids of the result are the commits of this run, in order",
        json!(round_commits) == json!(commits)
    )?;
    let commit = field(&r["rounds"][0]["commit"], "commit")?;
    let shown = git(&f.repo, &["show", "--stat", "--format=%H", commit])?;
    observe(w, o, "shownCommit", json!(shown.lines().next()));
    check!(
        w,
        "git show of one of them names it",
        shown.lines().next() == Some(commit)
    )?;
    let base = git(&f.repo, &["rev-list", "-1", "--skip=1", "HEAD"])?;
    observe(w, o, "previousCommit", json!(base));
    check!(
        w,
        "the base in the result is the commit the run started from",
        r["base"] == base
    )?;
    let bytes = fs::read(f.repo.join(MATH))?;
    observe(w, o, "mathAfterApproval", json!(bytes));
    check!(
        w,
        "the patch is in the work tree",
        bytes == FIXED.as_bytes()
    )?;
    let status = claim(f)?["status"].clone();
    observe(w, o, "claimAfterApproval", status.clone());
    check!(w, "the claim is closed as done", status == "done")
}

pub fn flow_entry_cut(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let name = "flow-entry-cut";
    record_flow(bin, out, scratch, name, name, |w, exe, o| {
        let skill = read_skill(&w.checkout()?, CLAUDE)?;
        let bash = find_bash()?;
        let f = FlowWorld::create(w)?;
        approve(&f)?;
        let cut = start_by_skill(
            w,
            &f,
            exe,
            &bash,
            &skill,
            &json!({}),
            &[("ZODCHI_FLOW_CUT", "submit write")],
        )?;
        check!(
            w,
            "the process was cut right after the write step was submitted",
            cut.code == 75
        )?;
        let status = claim(&f)?["status"].clone();
        observe(w, o, "claimAfterSubmitCut", status.clone());
        check!(w, "the claim stays open across the cut", status == "open")?;
        let id = run_id_of(w, &f)?;
        observe(w, o, "discoveredRunId", json!(id));
        check!(
            w,
            "the run id is found from the journal folder as the skill says",
            id.as_deref().is_some_and(valid_run_id)
        )?;
        let id = id.unwrap();
        let committed = by_shell(
            w,
            exe,
            &bash,
            &skill,
            RESUME,
            "<run-id>",
            &id,
            &[("ZODCHI_FLOW_CUT", "commit 1")],
        )?;
        check!(w, "cut after the commit of round 1", committed.code == 75)?;
        let commits = f.commits()?;
        observe(w, o, "commitsAtCut", json!(commits));
        check!(w, "the commit exists at the cut", commits.len() == 1)?;
        let res = by_shell(w, exe, &bash, &skill, RESUME, "<run-id>", &id, &[])?;
        read_like_skill(w, &f, o, &skill, &res)?;
        check!(w, "the resume is the same run", res.json["runId"] == id)?;
        let steps = f.steps()?;
        observe(w, o, "stepsAfterResume", json!(steps));
        check!(w, "each model step ran once", steps == STEPS)?;
        let events = events(&res.json)?;
        for step in ["write", "commit 1"] {
            let count = events
                .iter()
                .filter(|row| row["kind"] == "intent" && row["step"] == step)
                .count();
            observe(w, o, &format!("{step}IntentCount"), json!(count));
            check!(w, format!("one intent for {step}"), count == 1)?;
        }
        let count = fs::read_dir(w.zhome.join("flows"))?
            .collect::<io::Result<Vec<_>>>()?
            .len();
        observe(w, o, "runCount", json!(count));
        check!(w, "no second run was started", count == 1)?;
        let newest = run_id_of(w, &f)?;
        observe(w, o, "newestRunId", json!(newest));
        check!(
            w,
            "a finished run is still the newest one of its repository and label",
            newest.as_deref() == Some(id.as_str())
        )
    })
}

pub fn flow_entry_cut_result(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let name = "flow-entry-cut-result";
    record_flow(bin, out, scratch, name, name, |w, exe, o| {
        let skill = read_skill(&w.checkout()?, CLAUDE)?;
        let bash = find_bash()?;
        let f = FlowWorld::create(w)?;
        approve(&f)?;
        check!(
            w,
            "the skill does not leave out a run that has a result.json",
            skill
                .body
                .contains("A saved \x60result.json\x60 does not make it a finished run")
                && !skill.body.contains("which has no \x60result.json\x60")
        )?;
        let cut = start_by_skill(
            w,
            &f,
            exe,
            &bash,
            &skill,
            &json!({}),
            &[("ZODCHI_FLOW_CUT", "result")],
        )?;
        check!(
            w,
            "the process was cut after the result was saved",
            cut.code == 75
        )?;
        let status = claim(&f)?["status"].clone();
        observe(w, o, "claimAtSavedResult", status.clone());
        check!(
            w,
            "the claim is still open: nothing else could claim those files",
            status == "open"
        )?;
        let id = run_id_of(w, &f)?;
        let has_result = match &id {
            Some(id) => w
                .zhome
                .join("flows")
                .join(id)
                .join("result.json")
                .try_exists()?,
            None => false,
        };
        observe(
            w,
            o,
            "savedResultAtCut",
            json!({"runId":id,"exists":has_result}),
        );
        check!(
            w,
            "the run id is found although the journal already holds result.json",
            has_result
        )?;
        let id = id.unwrap();
        let steps = f.steps()?;
        observe(w, o, "stepsAtSavedResult", json!(steps));
        check!(w, "both model steps ran before the cut", steps == STEPS)?;
        let res = by_shell(w, exe, &bash, &skill, RESUME, "<run-id>", &id, &[])?;
        read_like_skill(w, &f, o, &skill, &res)?;
        check!(
            w,
            "the saved approval returns without a claim refusal or conflict",
            !has(&res.json, "refused") && !has(&res.json, "conflicts")
        )?;
        let steps = f.steps()?;
        observe(w, o, "stepsAfterResume", json!(steps));
        check!(
            w,
            "the resume is the same run and asked no model again",
            res.json["runId"] == id && steps == STEPS
        )
    })
}

fn detached_rule(body: &str) -> Option<Vec<&str>> {
    let mut lines = body.lines();
    let lead = lines.find(|line| line.starts_with("After a detached start or resume "))?;
    if lines.next()? != "" {
        return None;
    }
    let mut rule = vec![lead, ""];
    rule.extend(lines.take_while(|line| line.starts_with("- ")));
    (rule.len() > 2).then_some(rule)
}

fn check_skill_contract(w: &mut World, root: &Path) -> io::Result<Skill> {
    let codex = read_skill(root, CODEX)?;
    let claude = read_skill(root, CLAUDE)?;
    check!(
        w,
        "both skills are named zodchi-flow, as their folders",
        codex.name == "zodchi-flow" && claude.name == codex.name
    )?;
    check!(
        w,
        "each has its own description",
        !codex.description.is_empty()
            && !claude.description.is_empty()
            && codex.description != claude.description
    )?;
    check!(
        w,
        "the two skills share one body",
        codex.body == claude.body
    )?;
    let portable =
        fs::read_to_string(root.join("skills/zodchi-flow/SKILL.md"))?.replace("\r\n", "\n");
    let rule = detached_rule(&codex.body);
    let text = rule.as_deref().unwrap_or_default().join("\n");
    check!(
        w,
        "detached starts and resumes are followed by a wait",
        text.contains("start waiting right away") && text.contains("\x60--detach\x60")
    )?;
    check!(
        w,
        "Claude Code waits in the background and reports after notification",
        text.contains(
            "In Claude Code, start \x60zodchi flow wait <run-id>\x60 as a background command"
        ) && text.contains("Claude Code notifies you")
            && text.contains("Report the result to the person")
    )?;
    check!(
        w,
        "Codex repeats the bounded foreground wait on timeout",
        text.contains(
            "In Codex, run \x60zodchi flow wait <run-id> --timeout-min N\x60 in the foreground"
        ) && text.contains("repeat while the command exits 3")
    )?;
    check!(
        w,
        "the skill uses runs --active for discovery and keeps the person informed",
        text.contains("\x60zodchi flow runs --active\x60")
            && text.contains("they never have to ask for status")
    )?;
    check!(
        w,
        "the skill reads detailed status after the wait",
        text.contains("After the wait ends, use \x60zodchi flow status <run-id>\x60")
    )?;
    check!(
        w,
        "all three skills give the same detached-run instructions",
        detached_rule(&claude.body) == rule && detached_rule(&portable) == rule
    )?;
    for s in [&codex, &claude] {
        check!(
            w,
            format!("{}: foreground commands", s.rel),
            s.lines == [START, RESUME, RERUN]
        )?;
        check!(
            w,
            "the args file placeholder is quoted",
            s.lines[0].contains("--args \"<args-file>\"")
        )?;
        check!(
            w,
            "the examples stay in the foreground",
            s.lines.iter().all(|line| {
                let line = line
                    .replace("<args-file>", "")
                    .replace("<run-id>", "")
                    .replace("<step>", "");
                !line.trim_end().ends_with(['&', '|', ';', '<', '>'])
                    && !line.contains("nohup")
                    && !line
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .any(|word| matches!(word, "start" | "disown"))
            })
        )?;
        let lower = s.body.to_ascii_lowercase();
        check!(
            w,
            "the skill says to run in the foreground, with no &, no nohup",
            lower.contains("foreground")
                && s.body.contains("no \x60&\x60")
                && s.body.contains("no \x60nohup\x60")
        )?;
        check!(
            w,
            "the skill says to set the longest timeout the shell tool allows",
            lower.contains("timeout")
        )?;
        check!(
            w,
            "the skill forbids editing the journal",
            s.body
                .contains("Do not edit, delete or add files in the journal")
        )?;
        check!(
            w,
            "the skill forbids resubmitting and names resume",
            s.body.contains("Never resubmit a model step by hand")
                && s.body.contains("Resume is the only way back")
        )?;
        check!(
            w,
            "the skill forbids switching branches",
            s.body.contains("Never switch branches")
        )?;
        check!(
            w,
            "the brief carries the review boundary",
            ["## Review boundary", "Important:", "Out of scope:"]
                .into_iter()
                .all(|x| s.brief.contains(x))
        )?;
        let commands = s.lines.join("\n");
        check!(
            w,
            "no command pushes or forces",
            ["--no-verify", "--force", "git push", "push -f"]
                .into_iter()
                .all(|x| !commands.contains(x))
        )?;
        let hosts: Vec<_> = s
            .body
            .match_indices("://")
            .filter_map(|(index, _)| {
                let preceding = &s.body[..index];
                (preceding.ends_with("http") || preceding.ends_with("https"))
                    .then(|| {
                        s.body[index + 3..]
                            .split(|c: char| c.is_whitespace() || "/\"'\x60)".contains(c))
                            .next()
                            .unwrap_or_default()
                    })
                    .filter(|host| !host.is_empty())
            })
            .collect();
        check!(
            w,
            format!("{}: no real host ({})", s.rel, hosts.join(", ")),
            hosts
                .iter()
                .all(|host| matches!(*host, "example.org" | "example.com")
                    || host.ends_with(".example.org")
                    || host.ends_with(".example.com"))
        )?;
        for k in FIELDS.iter().chain(STOP_FIELDS) {
            check!(
                w,
                format!("the skill names result field {k}"),
                s.body.contains(&format!("\x60{k}\x60"))
            )?;
        }
        check!(
            w,
            "the skill says where to find the cut run",
            [".zodchi/flows/", "\x60run.json\x60", "\x60result.json\x60"]
                .into_iter()
                .all(|x| s.body.contains(x))
        )?;
    }
    check!(
        w,
        "the example has the six package fields",
        keys(&codex.example)? == ["brief", "checks", "files", "label", "repo", "verify"]
    )?;
    Ok(codex)
}

fn keys(value: &Value) -> io::Result<Vec<&str>> {
    let mut keys = value
        .as_object()
        .ok_or_else(|| io::Error::other("expected JSON object"))?
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    Ok(keys)
}

type Snapshot = BTreeMap<PathBuf, Option<Vec<u8>>>;

fn snapshot(root: &Path) -> io::Result<Option<Snapshot>> {
    fn walk(root: &Path, rel: &Path, result: &mut Snapshot) -> io::Result<()> {
        let path = root.join(rel);
        if fs::metadata(&path)?.is_dir() {
            result.insert(rel.to_owned(), None);
            for entry in fs::read_dir(path)? {
                walk(root, &rel.join(entry?.file_name()), result)?;
            }
        } else {
            result.insert(rel.to_owned(), Some(fs::read(path)?));
        }
        Ok(())
    }
    if !root.try_exists()? {
        return Ok(None);
    }
    let mut result = BTreeMap::new();
    walk(root, Path::new(""), &mut result)?;
    Ok(Some(result))
}

struct State {
    zhome: Option<Snapshot>,
    packages: Option<Snapshot>,
    repo: Option<Snapshot>,
    status: String,
    turns: Vec<String>,
}

fn state(w: &World, f: &FlowWorld) -> io::Result<State> {
    Ok(State {
        zhome: snapshot(&w.zhome)?,
        packages: snapshot(&f.home.join(".zodchi/packages"))?,
        repo: snapshot(&f.repo)?,
        status: git(
            &f.repo,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "-z",
                "-uall",
            ],
        )?,
        turns: f.steps()?,
    })
}

fn compare_state(
    w: &mut World,
    o: &mut Observations,
    name: &str,
    message: &str,
    before: &State,
    after: &State,
    check_home: bool,
) -> io::Result<()> {
    let home_equal = before.zhome == after.zhome;
    let packages_equal = before.packages == after.packages;
    let repo_equal = before.repo == after.repo;
    observe(
        w,
        o,
        name,
        json!({
            "zodchiHomeUnchanged": check_home.then_some(home_equal),
            "packagesUnchanged": packages_equal, "repoUnchanged": repo_equal,
            "beforeStatus": before.status, "status": after.status,
            "beforeSteps": before.turns, "steps": after.turns
        }),
    );
    check!(
        w,
        message,
        (!check_home || home_equal)
            && packages_equal
            && repo_equal
            && before.status == after.status
            && before.turns == after.turns
    )
}

const AGENT: &[(&str, &str)] = &[("ZODCHI_AGENT", "1")];
const PLAIN: &[(&str, &str)] = &[("ZODCHI_AGENT", "0")];

fn envelope(
    w: &mut World,
    code: i32,
    stderr: &str,
    kind: &str,
    expected: i32,
) -> io::Result<Value> {
    check!(
        w,
        "the process returns the envelope's exit code",
        code == expected
    )?;
    let line = stderr
        .strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    check!(
        w,
        "stderr contains exactly one envelope line",
        line.is_some_and(|s| !s.is_empty() && !s.contains(['\r', '\n']))
    )?;
    let payload: Value = serde_json::from_str(stderr)?;
    let error = &payload["error"];
    check!(
        w,
        "the error kind and exit code are machine-readable",
        error["kind"] == kind && error["exitCode"] == expected
    )?;
    check!(
        w,
        "the envelope has a message and a hint",
        ["message", "hint"]
            .iter()
            .all(|key| error[*key].as_str().is_some_and(|s| !s.is_empty()))
    )?;
    Ok(error.clone())
}

fn named<'a>(values: &'a Value, field: &str, name: &str) -> &'a Value {
    values
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row[field] == name))
        .unwrap_or(&Value::Null)
}

fn has_flag(command: &Value, name: &str, kind: &str) -> bool {
    named(&command["flags"], "name", name)["valueKind"] == kind
}

fn two_lines(stderr: &str) -> Vec<&str> {
    stderr
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn check_cli_contract(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    root: &Path,
    o: &mut Observations,
) -> io::Result<()> {
    let before = state(w, f)?;
    let usage = invoke(w, exe, &f.repo, &["--usage"], AGENT)?;
    check!(
        w,
        "--usage writes one JSON document to stdout",
        usage.code == 0 && usage.err.is_empty()
    )?;
    let children = |name: &str| &named(&usage.json["commands"], "name", name)["subcommands"];
    let flows = children("flow");
    let workflow = |name: &str| named(flows, "name", name);
    check!(
        w,
        "code-package lists --dry-run as a switch",
        has_flag(workflow("code-package"), "--dry-run", "boolean")
    )?;
    let verify: Vec<_> = rows(&workflow("verify")["flags"])?
        .iter()
        .filter(|value| value["name"] != "--help" && value["name"] != "-h")
        .collect();
    check!(
        w,
        "usage describes the model-free verification flags",
        json!(verify)
            == json!([
                {"name":"--args","valueKind":"json-file"},
                {"name":"--detach","valueKind":"boolean"},
                {"name":"--only","valueKind":"checks|verify"},
                {"name":"--repo","valueKind":"directory"},
                {"name":"--rerun","valueKind":"step"},
                {"name":"--resume","valueKind":"run-id"},
            ])
    )?;
    for control in ["close", "cancel"] {
        check!(
            w,
            format!("flow {control} takes a reason"),
            has_flag(workflow(control), "--reason", "text")
        )?;
    }
    check!(
        w,
        "flow video publish takes a JSON file",
        has_flag(
            named(&workflow("video")["subcommands"], "name", "publish"),
            "--file",
            "json-file"
        )
    )?;
    let catalog = invoke(w, exe, &f.repo, &["flow", "list"], PLAIN)?;
    check!(
        w,
        "usage includes every installed workflow",
        rows(&catalog.json["workflows"])?
            .iter()
            .all(|row| row["name"]
                .as_str()
                .is_some_and(|name| !workflow(name).is_null()))
    )?;
    let releases = children("release");
    check!(
        w,
        "release install takes an archive file",
        has_flag(named(releases, "name", "install"), "--archive", "file")
    )?;
    check!(
        w,
        "release build takes --archive as a switch",
        has_flag(named(releases, "name", "build"), "--archive", "boolean")
    )?;
    let build = invoke(w, exe, &f.repo, &["release", "build", "--archive"], PLAIN)?;
    let install = invoke(w, exe, &f.repo, &["release", "install", "--archive"], PLAIN)?;
    check!(
        w,
        "the release parser uses the advertised flag kinds",
        build.err.split('\n').next() == Some("Missing --out.")
            && install.err.split('\n').next() == Some("Missing value for --archive.")
    )?;
    for (path, key) in [
        ("~/.zodchi/flow.json", "credits"),
        (".zodchi/verify.json", "writerBlockedTools"),
    ] {
        let config = named(&usage.json["configFiles"], "path", path);
        check!(
            w,
            format!("usage describes {key} in {path}"),
            rows(&config["keys"])?.contains(&json!(key))
        )?;
    }
    check!(
        w,
        "usage lists environment names",
        ["ZODCHI_AGENT", "CODEX_HOME"]
            .iter()
            .all(|key| usage.json["environment"]
                .as_array()
                .is_some_and(|values| values.contains(&json!(key))))
    )?;
    check!(
        w,
        "usage lists the exit codes",
        keys(&usage.json["exitCodes"])? == ["0", "1", "2", "3"]
    )?;
    check!(
        w,
        "usage describes both meanings of code 3",
        keys(&usage.json["exitCodes"]["3"])? == ["pending", "sign-in"]
    )?;
    let invalid = ["flow", "runs", "--args", "x"];
    let help = invoke(w, exe, &f.repo, &["flow", "--help"], PLAIN)?;
    let old = invoke(w, exe, &f.repo, &invalid, PLAIN)?;
    check!(
        w,
        "the legacy call prints its usage to stderr",
        old.code == 1
            && old.out.is_empty()
            && old.err == format!("{}\n", field(&help.json, "usage")?)
    )?;
    let wrong = invoke(w, exe, &f.repo, &invalid, AGENT)?;
    envelope(w, wrong.code, &wrong.err, "wrong-call", 1)?;
    check!(
        w,
        "a malformed flow call has no result JSON",
        wrong.out.is_empty()
    )?;
    let private_path = w.dir.join("private-argument");
    let private = invoke(
        w,
        exe,
        &f.repo,
        &[
            "flow",
            "code-package",
            "--args",
            "x",
            path_text(&private_path),
        ],
        AGENT,
    )?;
    envelope(w, private.code, &private.err, "wrong-call", 1)?;
    check!(
        w,
        "invalid arguments are absent from the envelope",
        !private.err.contains("private-argument")
    )?;
    let status = invoke(
        w,
        exe,
        &f.repo,
        &["status", "--json", "missing-first", "missing-second"],
        PLAIN,
    )?;
    envelope(w, status.code, &status.err, "not-found", 2)?;
    check!(
        w,
        "redirected JSON status retains stdout when both keys are missing",
        status.json == json!([])
    )?;
    let missing = invoke(w, exe, &f.repo, &["status", "--json"], PLAIN)?;
    envelope(w, missing.code, &missing.err, "wrong-call", 2)?;
    let after = state(w, f)?;
    compare_state(
        w,
        o,
        "stateAfterRejectedCli",
        "usage and rejected calls leave source, home and model turns unchanged",
        &before,
        &after,
        true,
    )?;

    let home = w.dir.join("managed-home");
    let manifest = read_json(&root.join("package.json"))?;
    let version = field(&manifest, "version")?;
    let release = home.join("releases").join(version);
    fs::create_dir_all(release.parent().unwrap())?;
    let built = invoke(
        w,
        exe,
        &f.repo,
        &[
            "release",
            "build",
            "--source",
            path_text(root),
            "--out",
            path_text(&release),
        ],
        PLAIN,
    )?;
    check!(
        w,
        "the installed release fixture packages the local binary",
        built.code == 0
    )?;
    let cli = field(&built.json, "cli")?;
    let launcher = home.join(cli);
    fs::create_dir_all(launcher.parent().unwrap())?;
    fs::copy(release.join(cli), &launcher)?;
    write_json(
        &home.join("managed-release.json"),
        &json!({"active":version,"clients":[]}),
    )?;
    fs::write(
        home.join("release-activation.json"),
        "incomplete fixture record",
    )?;
    let installed = snapshot(&home)?;
    for argv in [
        invalid.as_slice(),
        &["flow", "code-package", "--args", "x", "--unexpected"],
    ] {
        let launched = invoke(w, &launcher, &f.repo, argv, AGENT)?;
        envelope(w, launched.code, &launched.err, "wrong-call", 1)?;
    }
    let lock = home.join("release-install.lock");
    let locked = lock.try_exists()?;
    observe(w, o, "lockAfterMalformedLaunch", json!(locked));
    check!(
        w,
        "the malformed call never takes the release lock",
        !locked
    )?;
    let unchanged = snapshot(&home)? == installed;
    observe(w, o, "managedHomeUnchanged", json!(unchanged));
    check!(
        w,
        "the launcher and release state are byte-identical",
        unchanged
    )?;
    let future = invoke(
        w,
        &launcher,
        &f.repo,
        &["flow", "future-workflow", "--args", "x"],
        AGENT,
    )?;
    let lines = two_lines(&future.err);
    check!(
        w,
        "the update warning and final error are separate JSON lines",
        lines.len() == 3 && lines[2].is_empty()
    )?;
    let warning: Value = serde_json::from_str(lines[0])?;
    check!(
        w,
        "the launcher checks for an update outside its catalog",
        warning["warning"]["kind"] == "release-update"
    )?;
    let locked = lock.try_exists()?;
    observe(w, o, "lockAfterFutureWorkflow", json!(locked));
    check!(w, "the start form enters the release update path", locked)?;
    envelope(w, future.code, &format!("{}\n", lines[1]), "wrong-call", 1)?;
    Ok(())
}

fn detached_consent(w: &mut World, f: &FlowWorld, exe: &Path, args: &Path) -> io::Result<Reply> {
    let argv = [
        "flow",
        "youtube-publish",
        "connect",
        "--args",
        path_text(args),
    ];
    let root = w.checkout()?;
    let stdout = w.dir.join("consent.stdout");
    let stderr = w.dir.join("consent.stderr");
    let mut command = Command::new(exe);
    command
        .args(argv)
        .current_dir(&f.repo)
        .envs(AGENT.iter().copied())
        .env("HOME", &w.home)
        .env("USERPROFILE", &w.home)
        .env("CODEX_HOME", &w.codex)
        .env("ZODCHI_HOME", &w.zhome)
        .env("ZODCHI_ROLES", root.join("roles"))
        .env(
            "ZODCHI_CODEX_BIN",
            root.join("scripts/e2e/fake-codex-flow.mjs"),
        )
        .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
        .env_remove("OPENAI_API_KEY")
        .env_remove("ZODCHI_DENYLIST")
        .env_remove("ZODCHI_FLOW_CUT")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000208); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        extern "C" {
            fn setsid() -> std::os::raw::c_int;
        }
        // setsid is async-signal-safe and drops the inherited controlling terminal.
        unsafe {
            command.pre_exec(|| {
                if setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    let mut record = json!({"program":exe,"argv":argv,"cwd":f.repo,"code":null,
        "stdout":null,"stderr":null,"timedOut":false});
    let result = (|| {
        let mut child = command.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                record["timedOut"] = json!(true);
                child.kill()?;
                break child.wait()?;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let code = status.code().unwrap_or(-1);
        let stdout = fs::read(stdout)?;
        let stderr = fs::read(stderr)?;
        let out = String::from_utf8_lossy(&stdout).into_owned();
        let err = String::from_utf8_lossy(&stderr).into_owned();
        record["code"] = json!(code);
        record["stdout"] = json!(out);
        record["stderr"] = json!(err);
        record["stdoutBytes"] = json!(stdout);
        record["stderrBytes"] = json!(stderr);
        if record["timedOut"] == true {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "consent command timed out",
            ));
        }
        if code == -1073741502 {
            return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
        }
        Ok(Reply::new(code, out, err))
    })();
    if let Err(error) = &result {
        record["error"] = json!(error.to_string());
    }
    w.commands.push(record);
    result
}

fn check_cli_diagnostics(w: &mut World, f: &FlowWorld, exe: &Path) -> io::Result<()> {
    let config = w.zhome.join("config.json");
    let warning = "Expected a JSON object in config.json. Using no limit on parallel jobs.";
    let warning_json = json!({"warning":{"kind":"config","message":warning}});
    fs::write(&config, "[]")?;
    let diagnostics = (|| {
        let human = invoke(w, exe, &f.repo, &["roles"], PLAIN)?;
        check!(
            w,
            "the config warning remains text in plain mode",
            human.code == 0 && human.err == format!("{warning}\n")
        )?;
        let machine = invoke(w, exe, &f.repo, &["roles"], AGENT)?;
        check!(
            w,
            "a successful command preserves its config warning as JSON in agent mode",
            machine.code == 0 && serde_json::from_str::<Value>(&machine.err)? == warning_json
        )?;
        let failed = invoke(
            w,
            exe,
            &f.repo,
            &["status", "--json", "missing-after-warning"],
            PLAIN,
        )?;
        let lines = two_lines(&failed.err);
        check!(
            w,
            "redirected --json status prints two complete JSON lines",
            lines.len() == 3 && lines[2].is_empty()
        )?;
        check!(
            w,
            "the warning precedes the error",
            serde_json::from_str::<Value>(lines[0])? == warning_json
        )?;
        envelope(w, failed.code, &format!("{}\n", lines[1]), "not-found", 2)?;
        Ok::<_, io::Error>(())
    })();
    let removal = fs::remove_file(config);
    diagnostics?;
    removal?;

    let args = w.dir.join("youtube-consent.json");
    write_json(
        &args,
        &json!({"profile":"fixture","channelId":format!("UC{}", "a".repeat(22)),
        "clientFile":w.dir.join("unused-desktop-client.json")}),
    )?;
    let consent = detached_consent(w, f, exe, &args)?;
    let error = envelope(w, consent.code, &consent.err, "sign-in", 3)?;
    check!(
        w,
        "consent without a controlling terminal produces no stdout result",
        consent.out.is_empty()
    )?;
    check!(
        w,
        "the consent hint points to a terminal and omits the local input path",
        contains(&error["hint"], "terminal") && !consent.err.contains("unused-desktop-client")
    )
}

fn local_package(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    bash: &Path,
    skill: &Skill,
    o: &mut Observations,
) -> io::Result<()> {
    approve(f)?;
    let file = skill_args(w, f, skill, &json!({}))?;
    let start = ["--args", path_text(&file)];
    let preview = ["--args", path_text(&file), "--dry-run"];
    let source = f.repo.join(MATH);
    let args = read_json(&file)?;
    let brief = Path::new(field(&args, "brief")?);
    let past = SystemTime::UNIX_EPOCH + Duration::from_secs(946_684_800);
    fs::File::options()
        .write(true)
        .open(&source)?
        .set_times(fs::FileTimes::new().set_accessed(past).set_modified(past))?;
    let before = state(w, f)?;
    let dry = package(w, f, exe, &preview, &[])?;
    let plan = &dry.json;
    check!(
        w,
        "dry run prints a single JSON plan for the package",
        json!([
            dry.code,
            plan["dryRun"],
            plan["label"],
            plan["branch"],
            plan["base"]
        ]) == json!([0, true, "clamp", "refs/heads/main", f.base])
    )?;
    check!(
        w,
        "the preview names the checkout",
        same_path(Path::new(field(plan, "repo")?), &f.repo)
    )?;
    check!(
        w,
        "the preview describes its claim and protected checks",
        json!([plan["files"], plan["protected"], plan["allowCheckChanges"]])
            == json!([
                [MATH],
                [
                    "test/",
                    "tests/",
                    "e2e/",
                    ".claude/skills/verify/",
                    ".agents/skills/verify/",
                    "skills/verify/",
                    ".zodchi/verify.json",
                    "REVIEW.md",
                    ".zodchi/workflows.json"
                ],
                []
            ])
    )?;
    check!(
        w,
        "the preview identifies both roles and their routes",
        plan["models"]
            == json!({
                "expertWriter":{"provider":"codex","model":"fake-writer","effort":"medium","route":"local codex gateway"},
                "reviewer":{"provider":"codex","model":"fake-reviewer","effort":"high","route":"local codex gateway"}
            })
    )?;
    check!(
        w,
        "attachments expose paths and byte counts",
        plan["prompt"]["attachments"]
            == json!([
                {"path":"brief","bytes":fs::metadata(brief)?.len()}, {"path":MATH,"bytes":STUB.len()}
            ])
    )?;
    let sections = rows(&plan["prompt"]["sections"])?;
    let names: Vec<_> = sections.iter().map(|section| &section["name"]).collect();
    check!(
        w,
        "the preview lists instructions, file manifest and rules",
        json!(names) == json!(["instructions", "files", "rules", "checkRules"])
    )?;
    check!(
        w,
        "the named sections expose byte counts only",
        sections.iter().all(
            |section| section.as_object().is_some_and(|object| object.len() == 2)
                && section["bytes"]
                    .as_u64()
                    .is_some_and(|bytes| (1..=9_007_199_254_740_991).contains(&bytes))
        )
    )?;
    check!(
        w,
        "neither the brief nor the claimed file content appears in the preview",
        !dry.out
            .contains("a clamp that lets a value out of its range")
            && !dry.out.contains(STUB.trim())
    )?;
    check!(
        w,
        "the preview reports screening, ordered commands and budget",
        json!([
            plan["screening"],
            plan["checks"],
            plan["verify"],
            plan["budget"]
        ]) == json!([
            {"brief":"screened","files":"screened","agentWorkspace":null}, ["node test/math.test.mjs"],
            ["node smoke.mjs"], {"rounds":3,"fixes":1,"continuations":0}
        ])
    )?;
    let after = state(w, f)?;
    compare_state(
        w,
        o,
        "stateAfterPreview",
        "the Zodchi home, claims, Git index and checkout are byte-identical and no model ran",
        &before,
        &after,
        true,
    )?;
    check!(
        w,
        "the fake Codex received zero model calls",
        f.steps()?.is_empty()
    )?;

    for flag in [&["--detach"][..], &["--resume", "unused-run"]] {
        let mut argv = preview.to_vec();
        argv.extend_from_slice(flag);
        let wrong = package(w, f, exe, &argv, &[])?;
        check!(
            w,
            format!("dry run combined with {} is a wrong call", flag[0]),
            wrong.code == 1 && wrong.err.contains("--dry-run")
        )?;
    }
    let mut research = vec!["research"];
    research.extend_from_slice(&preview);
    let unsupported = flow(w, f, exe, &research)?;
    check!(
        w,
        "research names code-package as the supported workflow",
        unsupported.code == 1 && unsupported.err.contains("code-package")
    )?;
    let after = state(w, f)?;
    compare_state(
        w,
        o,
        "stateAfterRejectedPreviewFlags",
        "rejected command lines leave the same state",
        &before,
        &after,
        true,
    )?;

    let denylist = w.dir.join("preview-denylist.txt");
    fs::write(&denylist, "Make clamp\nexport const clamp\n")?;
    let env = [("ZODCHI_DENYLIST", path_text(&denylist))];
    let screened = package(w, f, exe, &preview, &env)?;
    let screened_start = package(w, f, exe, &start, &env)?;
    check!(
        w,
        "dry run and start return the same privacy refusal",
        screened.code == screened_start.code && screened.json == screened_start.json
    )?;
    check!(w, "the input screening refusal exits 2", screened.code == 2)?;
    check!(
        w,
        "input screening checks the brief and the claimed file",
        screening_locations(field(&screened.json, "refused")?)
    )?;
    let after = state(w, f)?;
    compare_state(
        w,
        o,
        "stateAfterScreeningRefusal",
        "screening refuses before leaving any local effects",
        &before,
        &after,
        true,
    )?;

    fs::write(&source, FIXED)?;
    let dirty = state(w, f)?;
    let dirty_preview = package(w, f, exe, &preview, &[])?;
    let after = state(w, f)?;
    compare_state(
        w,
        o,
        "stateAfterDirtyPreview",
        "a preview does not change a dirty checkout or Zodchi state",
        &dirty,
        &after,
        true,
    )?;
    let dirty_start = package(w, f, exe, &start, &[])?;
    check!(
        w,
        "preview and start refuse a dirty claimed file identically",
        dirty_preview.code == dirty_start.code && dirty_preview.json == dirty_start.json
    )?;
    check!(
        w,
        "the refusal names the dirty claimed file",
        dirty_preview.code == 2
            && contains(
                &dirty_preview.json["refused"],
                "Uncommitted changes in package files: src/math.mjs"
            )
    )?;
    fs::write(&source, STUB)?;

    let res = start_by_skill(w, f, exe, bash, skill, &json!({}), &[])?;
    read_like_skill(w, f, o, skill, &res)?;
    let r = &res.json;
    check!(
        w,
        "one round, verified by args.verify, nothing open",
        rows(&r["rounds"])?.len() == 1
            && r["verifiedBy"] == "args.verify"
            && r["openFindings"] == json!([])
    )?;
    check!(
        w,
        "the pair is two distinct pinned Codex models",
        r["models"]
            == json!({
                "expertWriter":{"provider":"codex","model":"fake-writer","effort":"medium"},
                "reviewer":{"provider":"codex","model":"fake-reviewer","effort":"high"}
            })
    )?;
    let skipped = rows(&r["skipped"])?;
    check!(
        w,
        "skipped candidates are recorded with their reasons",
        skipped
            .iter()
            .any(|row| contains(row, "claude/opus: Claude is not an executor"))
            && skipped
                .iter()
                .any(|row| contains(row, "fake-writer: the same model as the writer"))
    )?;
    let logs = &r["verification"]["evidence"];
    check!(
        w,
        "the cheap check ran first, then verify, each with its real exit code",
        json!(evidence(logs)?) == json!([["checks", 0], ["args.verify", 0]])
    )?;
    let mut fallback_logs = Vec::new();
    let mut outside = true;
    for row in rows(logs)? {
        let log = Path::new(field(row, "log")?);
        fallback_logs.push(fs::read_to_string(log)?);
        outside &= !same_path(
            log.parent()
                .ok_or_else(|| io::Error::other("log has no parent"))?,
            &f.repo,
        ) && !path_text(log)
            .to_lowercase()
            .starts_with(&path_text(&f.repo).to_lowercase());
    }
    observe(w, o, "verificationLogs", json!(fallback_logs));
    check!(
        w,
        "each command has a non-empty log",
        fallback_logs.iter().all(|log| !log.trim().is_empty())
    )?;
    check!(w, "the logs are outside the checkout", outside)?;
    let message = git(&f.repo, &["log", "-1", "--format=%B"])?;
    observe(w, o, "commitMessage", json!(message));
    check!(
        w,
        "the commit message carries the stamp",
        message.starts_with("clamp: round 1")
            && message.contains("Verified: checks exit 0; args.verify exit 0")
    )?;
    check!(
        w,
        "the stamp names sources and exit codes, never a command",
        ["node ", "smoke", "math.test"]
            .into_iter()
            .all(|part| !message.contains(part))
    )?;
    let status = git(&f.repo, &["status", "--porcelain"])?;
    observe(w, o, "statusAfterCommit", json!(status));
    check!(
        w,
        "the work tree is clean after the commit",
        status.is_empty()
    )?;
    let steps = f.steps()?;
    observe(w, o, "stepsAfterApproval", json!(steps));
    check!(
        w,
        "the writer and the reviewer each ran once",
        steps == STEPS
    )?;
    let calls = turns(f)?;
    let writer = field(&calls[0], "prompt")?;
    let reviewer = field(&calls[1], "prompt")?;
    let template = writer.contains("## Review boundary")
        && writer.contains("a clamp that lets a value out of its range");
    let boundary = reviewer.contains("Out of scope: a second run started at the same instant");
    let review_base = reviewer.contains("REVIEW-BASE-MARKER")
        && reviewer.contains("<attachment path=\"REVIEW.base.md\">");
    let diff = reviewer.contains("<attachment path=\"change.diff\">")
        && reviewer.contains("Math.max(lo, x)");
    observe(
        w,
        o,
        "promptAttachments",
        json!({"writerBoundary":template,"reviewerBoundary":boundary,"reviewBase":review_base,"diff":diff}),
    );
    check!(
        w,
        "the writer got the templated brief with its review boundary",
        template
    )?;
    check!(w, "the reviewer got the review boundary", boundary)?;
    check!(
        w,
        "the review carries REVIEW.md of the base commit",
        review_base
    )?;
    check!(w, "the review carries the diff", diff)?;
    let again = by_shell(
        w,
        exe,
        bash,
        skill,
        RESUME,
        "<run-id>",
        field(r, "runId")?,
        &[],
    )?;
    let steps = f.steps()?;
    observe(w, o, "stepsAfterFinishedResume", json!(steps));
    check!(
        w,
        "resume of a finished run prints its result and runs nothing",
        again.code == 0
            && again.json["verdict"] == "approved"
            && rows(&again.json["rounds"])?.len() == 1
            && steps == STEPS
    )?;
    let override_args = json!({"branch":"elsewhere"});
    let refused = start_by_skill(w, f, exe, bash, skill, &override_args, &[])?;
    check!(
        w,
        "exit 2 and refusal name the unsupported option",
        refused.code == 2 && contains(&refused.json["refused"], "args.branch is not supported")
    )?;
    let agent = start_by_skill(w, f, exe, bash, skill, &override_args, AGENT)?;
    check!(
        w,
        "a workflow refusal remains structured stdout in agent mode",
        agent.code == 2 && agent.json == refused.json && agent.err.is_empty()
    )
}

fn screening_locations(refused: &str) -> bool {
    let Some((_, lines)) = refused.split_once("would be withheld: the brief:") else {
        return false;
    };
    let Some((brief, lines)) = lines.split_once(" (private-word), src/math.mjs:") else {
        return false;
    };
    let Some((file, _)) = lines.split_once(" (private-word).") else {
        return false;
    };
    [brief, file]
        .iter()
        .all(|text| !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit()))
}

fn verification_config(
    f: &FlowWorld,
    value: &Value,
    message: &str,
    explicit_separator: bool,
) -> io::Result<PathBuf> {
    let config = f.repo.join(".zodchi").join("verify.json");
    fs::create_dir_all(config.parent().unwrap())?;
    write_json(&config, value)?;
    if explicit_separator {
        git(&f.repo, &["add", "--", ".zodchi/verify.json"])?;
    } else {
        git(&f.repo, &["add", ".zodchi/verify.json"])?;
    }
    fixture_commit(&f.repo, &["-qm", message])?;
    Ok(config)
}

fn branch_review(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    args: &Path,
    head: &str,
    key: &str,
    value: Value,
) -> io::Result<Reply> {
    let mut input = json!({"repo":f.repo,"base":f.base,"head":head,"label":"clamp-review","author":"codex/fake-writer"});
    input[key] = value;
    write_json(args, &input)?;
    flow(w, f, exe, &["branch-review", "--args", path_text(args)])
}

fn check_commit_verification(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    o: &mut Observations,
) -> io::Result<()> {
    let config = verification_config(
        f,
        &json!({
            "setup":["echo ready > .verify-ready"],
            "checks":["test -f .verify-ready && test \"$VERIFY_FIXTURE\" = committed && node test/math.test.mjs"],
            "verify":["node smoke.mjs"],
            "full":{"run":"local","commands":["echo full verification"]},
            "tools":["node"],"env":{"VERIFY_FIXTURE":"committed"}
        }),
        "declare verification",
        true,
    )?;
    let commit = git(&f.repo, &["rev-parse", "HEAD"])?;
    let tree = git(&f.repo, &["rev-parse", "HEAD^{tree}"])?;
    observe(
        w,
        o,
        "declaredVerificationRevision",
        json!({"commit":commit,"tree":tree}),
    );
    write_json(&config, &json!({"checks":["exit 51"]}))?;
    fs::write(f.repo.join(MATH), STUB)?;
    let before = state(w, f)?;

    let ok = flow(w, f, exe, &["verify", "HEAD"])?;
    let r = &ok.json;
    check!(
        w,
        "verify HEAD uses the committed plan and tree even with local edits",
        json!([ok.code, r["verdict"], r["commit"], r["tree"]])
            == json!([0, "passed", commit, tree])
    )?;
    let commands = &r["commands"];
    check!(
        w,
        "setup, checks, verify and local full verification run in order",
        json!(evidence(commands)?)
            == json!([["setup", 0], ["checks", 0], ["verify", 0], ["verify", 0]])
    )?;
    let mut logs = Vec::new();
    for row in rows(commands)? {
        let path = Path::new(field(row, "log")?);
        let duration = row["ms"]
            .as_i64()
            .is_some_and(|ms| (-9_007_199_254_740_991..=9_007_199_254_740_991).contains(&ms));
        logs.push(json!({"absolute":path.is_absolute(),"exists":path.try_exists()?,"hasDuration":duration}));
    }
    observe(w, o, "commitVerificationLogs", json!(logs));
    check!(
        w,
        "each command includes duration and a full log path",
        logs.iter().all(|row| row["absolute"] == true
            && row["exists"] == true
            && row["hasDuration"] == true)
    )?;
    let receipts: Vec<_> = rows(commands)?.iter().map(|row|
        json!({"command":row["command"],"exitCode":row["exitCode"],"output":row["output"]})).collect();
    check!(
        w,
        "the receipt has the checked tree and screened evidence in branch-review format",
        r["receipt"] == json!({"head":commit,"tree":tree,"commands":receipts})
    )?;
    check!(
        w,
        "the journal path names the verify run",
        Path::new(field(r, "journal")?)
            .file_name()
            .and_then(|s| s.to_str())
            == Some(field(r, "runId")?)
    )?;

    let args = w.dir.join("verify args.json");
    let arg = path_text(&args);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let canary = format!("verify-canary-{}-{nonce}", std::process::id());
    write_json(
        &args,
        &json!({
            "setup":["test \"$VERIFY_FIXTURE\" = override"],
            "checks":["exit 52"],
            "verify":["test \"$VERIFY_FIXTURE\" = override || exit 53; printf '%s=%s\\n' password \"$VERIFY_OUTPUT_CANARY\"; echo \"visible output\"; exit 7"],
            "env":{"VERIFY_FIXTURE":"override","VERIFY_OUTPUT_CANARY":&canary},"tools":["node"]
        }),
    )?;
    let failed = flow(
        w,
        f,
        exe,
        &["verify", &commit, "--args", arg, "--only", "verify"],
    )?;
    check!(
        w,
        "only verify skips cheap checks and a failure prevents local full verification",
        failed.code == 2
            && failed.json["verdict"] == "failed"
            && json!(evidence(&failed.json["commands"])?) == json!([["setup", 0], ["verify", 7]])
    )?;
    let command = &failed.json["commands"][1];
    let full_log = fs::read_to_string(field(command, "log")?)?;
    let unscreened = full_log
        .lines()
        .any(|line| line.split_once('=') == Some(("password", canary.as_str())));
    observe(
        w,
        o,
        "verificationLogRetainsFixtureValue",
        json!(unscreened),
    );
    check!(
        w,
        "stdout is screened and the journal keeps the full log",
        contains(&command["output"], "visible output")
            && !failed.out.contains(canary.as_str())
            && unscreened
    )?;

    let cwd = w.dir.clone();
    let detached = invoke(
        w,
        exe,
        &cwd,
        &[
            "flow",
            "verify",
            &commit,
            "--repo",
            path_text(&f.repo),
            "--only",
            "checks",
            "--detach",
        ],
        &[],
    )?;
    check!(
        w,
        "verify can start a worker from outside the repo",
        detached.code == 0 && detached.json["status"] == "submitted"
    )?;
    let id = field(&detached.json, "runId")?;
    let wait = flow(w, f, exe, &["wait", id, "--timeout-min", "0.5"])?;
    check!(
        w,
        "wait reports a passed verify worker as successful",
        wait.code == 0 && wait.json["workflow"] == "verify" && wait.json["status"] == "finished"
    )?;
    let status = flow(w, f, exe, &["status", id])?;
    check!(
        w,
        "status returns the worker result for only checks",
        json!(evidence(&status.json["result"]["commands"])?)
            == json!([["setup", 0], ["checks", 0]])
    )?;
    let runs = flow(w, f, exe, &["runs"])?;
    check!(
        w,
        "runs lists the verification journal",
        rows(&runs.json)?.iter().any(|row| row["runId"] == id
            && row["workflow"] == "verify"
            && row["status"] == "finished")
    )?;

    let cut = invoke(
        w,
        exe,
        &f.repo,
        &["flow", "verify", &commit, "--only", "checks"],
        &[("ZODCHI_FLOW_CUT", "verify setup #1")],
    )?;
    check!(
        w,
        "the check runner can be cut after a recorded setup command",
        cut.code == 75
    )?;
    let runs = flow(w, f, exe, &["runs"])?;
    let opened: Vec<_> = rows(&runs.json)?
        .iter()
        .filter(|row| row["workflow"] == "verify" && row["status"] == "interrupted")
        .collect();
    check!(
        w,
        "the cut created an interrupted verify journal",
        opened.len() == 1
    )?;
    let resumed = flow(
        w,
        f,
        exe,
        &["verify", "--resume", field(opened[0], "runId")?],
    )?;
    check!(
        w,
        "resume continues on the pinned checkout and reuses the setup receipt",
        resumed.code == 0
            && resumed.json["commit"] == commit
            && json!(sources(&resumed.json["commands"])?) == json!(["setup", "checks"])
    )?;
    let events = events(&resumed.json)?;
    let indexes: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "check started")
        .map(|row| &row["commandIndex"])
        .collect();
    observe(w, o, "resumedCheckStarts", json!(indexes));
    check!(
        w,
        "resume starts only the remaining check",
        json!(indexes) == json!([1, 2])
    )?;

    write_json(&args, &json!({"tools":["zodchi-missing-verify-tool"]}))?;
    let missing = flow(w, f, exe, &["verify", &commit, "--args", arg])?;
    check!(
        w,
        "a required tool override is checked before launching commands",
        missing.code == 2
            && missing.json["verdict"] == "failed"
            && missing.json["commands"] == json!([])
    )?;
    check!(
        w,
        "the verification stop names the missing tool",
        contains(&missing.json["infra"], "zodchi-missing-verify-tool")
    )?;
    let closed = flow(
        w,
        f,
        exe,
        &[
            "close",
            field(&missing.json, "runId")?,
            "--reason",
            "fixture complete",
        ],
    )?;
    check!(
        w,
        "close works for a stopped verification journal",
        closed.code == 0
            && closed.json["workflow"] == "verify"
            && closed.json["status"] == "closed"
    )?;
    let wrong = invoke(
        w,
        exe,
        &f.repo,
        &["flow", "verify", "missing-verify-ref"],
        AGENT,
    )?;
    envelope(w, wrong.code, &wrong.err, "wrong-call", 1)?;
    check!(
        w,
        "a wrong ref produces no result stdout",
        wrong.out.is_empty()
    )?;
    let after = state(w, f)?;
    compare_state(
        w,
        o,
        "stateAfterCommitVerification",
        "commit verification takes no claim, leaves the checkout intact, and makes no model call",
        &before,
        &after,
        false,
    )?;

    let review_args = w.dir.join("review-args.json");
    write_json(&args, &json!({"checks":["node smoke.mjs"]}))?;
    let earlier = flow(
        w,
        f,
        exe,
        &["verify", &f.base, "--args", arg, "--only", "checks"],
    )?;
    check!(
        w,
        "the earlier tree has its own passing verification",
        earlier.code == 0 && earlier.json["commit"] == f.base
    )?;
    let wrong = branch_review(
        w,
        f,
        exe,
        &review_args,
        &commit,
        "verificationRun",
        earlier.json["runId"].clone(),
    )?;
    check!(
        w,
        "branch-review refuses a passing verify run for another tree",
        wrong.code == 2 && contains(&wrong.json["refused"], "no passing checks for tree")
    )?;
    check!(
        w,
        "the failed verification checked the candidate tree",
        failed.json["tree"] == tree
    )?;
    let failed_review = branch_review(
        w,
        f,
        exe,
        &review_args,
        &commit,
        "verificationRun",
        failed.json["runId"].clone(),
    )?;
    check!(
        w,
        "branch-review refuses failed verification for the correct tree",
        failed_review.code == 2
            && contains(&failed_review.json["refused"], "no passing checks for tree")
    )?;
    let steps = f.steps()?;
    observe(w, o, "stepsAfterRejectedVerificationEvidence", json!(steps));
    check!(
        w,
        "verification and refused evidence references call no model",
        steps == after.turns
    )?;

    let same_tree = git(
        &f.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &commit,
            "-m",
            "same candidate tree",
        ],
    )?;
    observe(w, o, "sameTreeHead", json!(same_tree));
    f.answer("review", &FlowWorld::review("approved", vec![]))?;
    let linked = branch_review(
        w,
        f,
        exe,
        &review_args,
        &same_tree,
        "verificationRun",
        r["runId"].clone(),
    )?;
    check!(
        w,
        "branch-review links passing verify evidence for the same tree",
        json!([
            linked.code,
            linked.json["head"],
            linked.json["verificationRun"],
            linked.json["tree"]
        ]) == json!([0, same_tree, r["runId"], tree])
    )?;
    let request = Path::new(field(&linked.json, "journal")?)
        .join("requests")
        .join(format!(
            "flow-{}-review.json",
            field(&linked.json, "runId")?
        ));
    let request = read_json(&request)?;
    let attachment = field(&request, "prompt")?
        .split_once("<attachment path=\"verification.json\">\n")
        .and_then(|(_, rest)| {
            rest.split_once("\n</attachment>")
                .map(|(content, _)| content)
        });
    check!(
        w,
        "the review request contains verification.json",
        attachment.is_some()
    )?;
    let attached: Value = serde_json::from_str(attachment.unwrap())?;
    observe(w, o, "attachedVerificationEvidence", attached.clone());
    check!(
        w,
        "review receives screened evidence attributed to its verify run",
        json!([attached["runId"], attached["tree"], attached["commands"]])
            == json!([r["runId"], tree, r["receipt"]["commands"]])
    )?;

    let receipt = w.dir.join("verification-receipt.json");
    write_json(&receipt, &r["receipt"])?;
    let from_file = branch_review(
        w,
        f,
        exe,
        &review_args,
        &commit,
        "verificationFile",
        json!(receipt),
    )?;
    let mut expected = after.turns;
    expected.extend(["review".into(), "review".into()]);
    let steps = f.steps()?;
    observe(w, o, "stepsAfterVerificationReceipt", json!(steps));
    check!(
        w,
        "the generated receipt works as a coordinator verificationFile",
        from_file.code == 0
            && from_file.json["verificationReceipt"]["tree"] == tree
            && steps == expected
    )
}

fn fixture_args(w: &World, f: &FlowWorld, number: usize, extra: &Value) -> io::Result<PathBuf> {
    let args = w
        .dir
        .join(format!("args-00000000-0000-4000-8000-{number:012}.json"));
    f.args(&args, extra)?;
    Ok(args)
}

fn check_dry_run_claims(w: &mut World, exe: &Path, o: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-entry-claimed-preview")?;
    let f = FlowWorld::create(w)?;
    let mut answer = FlowWorld::patch(vec![], "clamp keeps x in range");
    answer["status"] = json!("blocked");
    answer["questions"] = json!(["Please confirm the edit."]);
    f.answer("write", &answer)?;
    let file = fixture_args(w, &f, 1, &json!({}))?;
    let held = package(w, &f, exe, &["--args", path_text(&file)], &[])?;
    let status = claim(&f)?["status"].clone();
    observe(w, o, "heldClaimStatus", status.clone());
    check!(
        w,
        "the first run holds the file claim without editing the checkout",
        held.code == 2 && held.json["status"] == "waiting" && status == "open"
    )?;
    let id = field(&held.json, "runId")?;
    for (index, (overlap, conflict)) in [
        (
            json!({"label":"another-clamp"}),
            format!("clamp (run {id}): src/math.mjs"),
        ),
        (
            json!({"files":["src/other.mjs"]}),
            format!("clamp (run {id}): an open package of this label"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let args = fixture_args(w, &f, index + 2, &overlap)?;
        let before = state(w, &f)?;
        let dry = package(w, &f, exe, &["--args", path_text(&args), "--dry-run"], &[])?;
        let after = state(w, &f)?;
        compare_state(
            w,
            o,
            "stateAfterClaimPreview",
            "a dry-run claim refusal writes no claim or journal and calls no model",
            &before,
            &after,
            true,
        )?;
        check!(
            w,
            "the preview names the open claim and its conflict",
            dry.code == 2 && contains(&dry.json["refused"], &conflict)
        )?;
        let real = package(w, &f, exe, &["--args", path_text(&args)], &[])?;
        let steps = f.steps()?;
        observe(w, o, "stepsAfterClaimConflict", json!(steps));
        check!(
            w,
            "preview and real start report the same conflict",
            real.code == dry.code
                && real.json["refused"] == dry.json["refused"]
                && real.json["conflicts"] == dry.json["conflicts"]
                && steps == ["write"]
        )?;
    }
    Ok(())
}

fn check_analysis_writer(w: &mut World, exe: &Path, o: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-entry-analysis-writer")?;
    let f = FlowWorld::create(w)?;
    verification_config(
        &f,
        &json!({"writerBlockedTools":["cargo"]}),
        "Declare a writer build guard",
        false,
    )?;
    let writer = json!({"provider":"codex","model":"fixture-analysis-writer","effort":"high"});
    let models = json!({"hardWriter":{"candidates":[writer]}});
    let args = fixture_args(w, &f, 1, &json!({"kind":"other","models":models}))?;
    let invalid = package(w, &f, exe, &["--args", path_text(&args), "--dry-run"], &[])?;
    check!(
        w,
        "unknown task kinds are refused",
        invalid.code == 2 && contains(&invalid.json["refused"], "args.kind")
    )?;
    let args = fixture_args(
        w,
        &f,
        2,
        &json!({"mode":"agent","kind":"analysis","models":models}),
    )?;
    let agent = package(w, &f, exe, &["--args", path_text(&args), "--dry-run"], &[])?;
    check!(
        w,
        "agent preview selects the hardWriter role for analysis",
        agent.code == 0 && agent.json["models"]["hardWriter"]["model"] == writer["model"]
    )?;
    approve(&f)?;
    let args = fixture_args(w, &f, 3, &json!({"kind":"analysis","models":models}))?;
    let result = package(w, &f, exe, &["--args", path_text(&args)], &[])?;
    let steps = f.steps()?;
    observe(w, o, "analysisSteps", json!(steps));
    check!(
        w,
        "the analysis package runs with the hardWriter candidate",
        result.code == 0
            && result.json["approved"] == true
            && result.json["models"]["hardWriter"] == writer
            && steps == STEPS
    )?;
    let events = events(&result.json)?;
    let intent = events
        .iter()
        .find(|event| event["kind"] == "intent" && event["step"] == "write")
        .unwrap_or(&Value::Null);
    observe(
        w,
        o,
        "analysisWriterIntent",
        json!({"model":intent["model"],"writerBuildGuard":intent["writerBuildGuard"]}),
    );
    check!(
        w,
        "the dispatched writer uses the selected candidate",
        intent["model"] == writer["model"]
    )?;
    check!(
        w,
        "the expert route records rule-only enforcement",
        intent["writerBuildGuard"] == json!({"mode":"rule-only","reason":"writer has no shell"})
    )?;
    check!(
        w,
        "the expert route reports rule-only enforcement at turn start",
        result
            .err
            .contains("rule-only writer build enforcement (writer has no shell)")
    )?;
    let status = flow(w, &f, exe, &["status", field(&result.json, "runId")?])?;
    check!(
        w,
        "status exposes the expert guard with zero denials",
        status.code == 0 && status.json["writerToolDenials"] == json!({"count":0,"latest":null})
    )?;
    let calls = turns(&f)?;
    let turn = calls
        .first()
        .ok_or_else(|| io::Error::other("analysis writer turn missing"))?;
    let prohibition = contains(&turn["prompt"], "Do not build or run tests");
    let shell = &turn["config"]["shell_environment_policy.set"];
    observe(
        w,
        o,
        "analysisWriterPromptAndShell",
        json!({"prohibition":prohibition,"shell":shell}),
    );
    check!(
        w,
        "the expert receives the prohibition without shell configuration",
        prohibition
            && (shell.is_null() || shell == false || shell == "" || shell.as_f64() == Some(0.0))
    )
}

fn check_wave(w: &mut World, exe: &Path, o: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-entry-wave")?;
    let f = FlowWorld::create(w)?;
    verification_config(
        &f,
        &json!({
            "full":{"run":"local","commands":["node smoke.mjs --fail"]},
            "writerEnv":{"FLOW_WAVE_FIXTURE":"preserved"}
        }),
        "Declare full verification",
        false,
    )?;
    let args = fixture_args(
        w,
        &f,
        1,
        &json!({"wave":true,"mode":"agent","verify":["node smoke.mjs --fail"]}),
    )?;
    f.answer(
        "write",
        &json!({"status":"done","summary":"Clamp is ready for integration.",
        "criteria":[],"questions":[],"changedFiles":[],"checks":[],"flowWrites":{(MATH):FIXED}}),
    )?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    let res = package(w, &f, exe, &["--args", path_text(&args)], &[])?;
    let r = &res.json;
    check!(
        w,
        "wave integration owns verification of the approved package",
        json!([
            res.code,
            r["approved"],
            r["verifiedBy"],
            r["rounds"][0]["verification"]["verifiedBy"]
        ]) == json!([0, true, "wave-integration", "wave-integration"])
    )?;
    check!(
        w,
        "wave still runs checks and skips the failing verify command",
        json!(evidence(&r["verification"]["evidence"])?) == json!([["checks", 0]])
    )?;
    check!(
        w,
        "full verification also waits for wave integration",
        r["fullVerification"].is_null()
            || r["fullVerification"] == false
            || r["fullVerification"] == ""
            || r["fullVerification"].as_f64() == Some(0.0)
    )?;
    let calls = turns(&f)?;
    let [writer, reviewer, ..] = calls.as_slice() else {
        return Err(io::Error::other("wave writer or reviewer turn missing"));
    };
    let prompt = field(writer, "prompt")?;
    let deferred = prompt.contains("Do not build or run tests")
        && prompt
            .contains("The lead builds and runs end-to-end verification after wave integration.")
        && !prompt.contains("Run relevant checks from this workspace before handing off");
    check!(
        w,
        "the writer leaves builds and tests to the lead",
        deferred
    )?;
    let shell = &writer["config"]["shell_environment_policy.set"];
    check!(
        w,
        "legacy configurations set the writer environment without a guard list",
        shell == &json!({"FLOW_WAVE_FIXTURE":"preserved"})
    )?;
    let review_defers = contains(
        &reviewer["prompt"],
        "End-to-end verification runs at wave integration.",
    ) && contains(
        &reviewer["prompt"],
        "Missing local end-to-end evidence alone is not an important finding.",
    );
    observe(
        w,
        o,
        "wavePromptAndShell",
        json!({"writerDefersVerification":deferred,"writerShell":shell,"reviewDefersVerification":review_defers}),
    );
    check!(
        w,
        "the review prompt explains deferred evidence",
        review_defers
    )
}

pub fn flow_entry_local(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let name = "flow-entry-local";
    record_flow(bin, out, scratch, name, name, |w, exe, o| {
        let root = w.checkout()?;
        let bash = find_bash()?;
        let skill = check_skill_contract(w, &root)?;
        let f = FlowWorld::create(w)?;
        check_cli_contract(w, &f, exe, &root, o)?;
        check_cli_diagnostics(w, &f, exe)?;
        local_package(w, &f, exe, &bash, &skill, o)?;
        check_commit_verification(w, &f, exe, o)?;
        check_dry_run_claims(w, exe, o)?;
        check_analysis_writer(w, exe, o)?;
        check_wave(w, exe, o)
    })
}
