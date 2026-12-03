//! An operator-approved release, with separate evidence for every irreversible step.

use crate::{
    boundary::{self, Launch},
    input_common,
    journal::{self, Journal},
    Exit,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use zodchi_core::{
    config::Config,
    process::{command_without_window, run as process_run},
    util::{fail, iso, sha256_hex, GatewayError, Result},
};
use zodchi_flow_engine::verify::{self, release::Target};

pub(crate) const NAME: &str = "release-sequence";
pub(crate) const VERSION: &str = "1";
const PR: &str = "pull request";
const REVIEW: &str = "review and CI";
const MERGE: &str = "squash merge";
const VERIFY: &str = "verify release";
const TAG: &str = "annotated tag";
const RELEASE: &str = "release assets";
const INSTALL: &str = "install release";

struct Plan {
    repo: PathBuf,
    repository: String,
    version: String,
    source: String,
    main: String,
    head: String,
    base: String,
    reviewer: String,
    pr: Option<u64>,
    pr_ci: Vec<u64>,
    pr_jobs: BTreeMap<u64, BTreeSet<String>>,
    final_ci: Option<u64>,
    release_workflow: u64,
    platform: String,
    assets: BTreeSet<String>,
}

fn require(ok: bool, why: impl Into<String>) -> Result<()> {
    if ok {
        Ok(())
    } else {
        fail(why)
    }
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| GatewayError(format!("Missing or invalid {name}.")))
}

fn object(value: &Value, allowed: &[&str], name: &str) -> Result<()> {
    require(
        value
            .as_object()
            .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str()))),
        format!("Invalid or unknown fields in {name}."),
    )
}

fn positive(value: &Value) -> Option<u64> {
    value.as_u64().filter(|id| *id > 0)
}

fn optional_id(value: &Value, key: &str) -> Result<Option<u64>> {
    value
        .get(key)
        .map(|id| positive(id).ok_or_else(|| GatewayError(format!("Invalid {key}."))))
        .transpose()
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn sha(text: &str) -> bool {
    hex(text, 40) && text.bytes().any(|b| b != b'0')
}

fn name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !text.ends_with('.')
}

fn branch(text: &str) -> bool {
    text.strip_prefix("refs/heads/").is_some_and(|s| {
        !s.contains("..")
            && s.split('/')
                .all(|part| name(part) && !part.ends_with(".lock"))
    })
}

impl Plan {
    fn parse(raw: &Value) -> Result<Self> {
        object(raw, &["repo", "releasePlan"], "arguments")?;
        let repo = PathBuf::from(field(raw, "repo")?);
        require(
            repo.is_absolute(),
            "repo must be an absolute checkout path.",
        )?;
        let p = &raw["releasePlan"];
        object(
            p,
            &[
                "approved",
                "approval",
                "repository",
                "version",
                "sourceRef",
                "mainRef",
                "reviewedSha",
                "mainSha",
                "reviewer",
                "pullRequest",
                "prCiWorkflows",
                "prCiJobs",
                "finalCiWorkflow",
                "releaseWorkflow",
                "platform",
                "assets",
            ],
            "releasePlan",
        )?;
        require(
            p["approved"] == true,
            "Supply the existing owner-approved release plan with approved: true.",
        )?;
        field(p, "approval")?;
        let repository = field(p, "repository")?.to_ascii_lowercase();
        require(
            repository
                .split_once('/')
                .is_some_and(|(owner, repo)| name(owner) && name(repo)),
            "repository must be a GitHub owner/repository pair.",
        )?;
        let version = field(p, "version")?;
        let parts: Vec<_> = version.split('.').collect();
        require(
            parts.len() == 3
                && parts.iter().all(|part| {
                    part.parse::<u64>()
                        .ok()
                        .is_some_and(|n| n.to_string() == *part)
                }),
            "version must be a stable X.Y.Z version.",
        )?;
        let source = field(p, "sourceRef")?;
        let main = field(p, "mainRef")?;
        require(
            branch(source) && branch(main) && source != main,
            "Supply distinct full sourceRef and mainRef branch refs.",
        )?;
        let head = field(p, "reviewedSha")?;
        let base = field(p, "mainSha")?;
        require(
            sha(head) && sha(base) && head != base,
            "Supply distinct exact lowercase reviewedSha and mainSha commits.",
        )?;
        let reviewer = field(p, "reviewer")?;
        require(
            name(reviewer),
            "reviewer must be the independent GitHub reviewer's login.",
        )?;
        let mut seen = BTreeSet::new();
        let ci = array(&p["prCiWorkflows"], "prCiWorkflows")?
            .iter()
            .map(|id| {
                positive(id).filter(|id| seen.insert(*id)).ok_or_else(|| {
                    GatewayError("Supply distinct positive prCiWorkflows IDs.".into())
                })
            })
            .collect::<Result<Vec<_>>>()?;
        require(
            !ci.is_empty(),
            "Supply at least one numeric prCiWorkflows ID.",
        )?;
        let mut pr_jobs = BTreeMap::new();
        if let Some(jobs) = p.get("prCiJobs") {
            let jobs = jobs.as_object().ok_or_else(|| {
                GatewayError(
                    "prCiJobs must map approved PR workflow IDs to arrays of job names.".into(),
                )
            })?;
            for (key, names) in jobs {
                let id = ci
                    .iter()
                    .copied()
                    .find(|id| id.to_string() == *key)
                    .ok_or_else(|| {
                        GatewayError(format!(
                            "prCiJobs workflow {key} is absent from prCiWorkflows."
                        ))
                    })?;
                let mut required = BTreeSet::new();
                for value in array(names, "required PR job names")? {
                    let job = value
                        .as_str()
                        .filter(|job| {
                            !job.is_empty()
                                && job.trim() == *job
                                && !job.chars().any(char::is_control)
                        })
                        .ok_or_else(|| {
                            GatewayError(format!("Invalid required PR job name for workflow {id}."))
                        })?;
                    require(
                        required.insert(job.to_owned()),
                        format!("Duplicate PR job {job:?} for workflow {id}."),
                    )?;
                }
                require(
                    !required.is_empty(),
                    format!("Require at least one PR job name for workflow {id}."),
                )?;
                pr_jobs.insert(id, required);
            }
        }
        let release_workflow = positive(&p["releaseWorkflow"])
            .ok_or_else(|| GatewayError("Supply a numeric releaseWorkflow ID.".into()))?;
        require(
            !ci.contains(&release_workflow),
            "The release workflow must have a distinct identity.",
        )?;
        let final_ci = optional_id(p, "finalCiWorkflow")?;
        require(
            final_ci != Some(release_workflow),
            "The final CI workflow must precede the release workflow.",
        )?;
        let platform = field(p, "platform")?;
        require(
            matches!(
                platform,
                "win32-x64" | "linux-x64" | "darwin-x64" | "darwin-arm64"
            ),
            "Unsupported release platform.",
        )?;
        let asset_list = array(&p["assets"], "assets")?;
        let mut assets = BTreeSet::new();
        for asset in asset_list {
            let asset = asset
                .as_str()
                .filter(|s| name(s))
                .ok_or_else(|| GatewayError("Invalid asset filename.".into()))?;
            require(
                assets.insert(asset.into()),
                format!("Duplicate asset {asset}."),
            )?;
        }
        let plan = Self {
            repo,
            repository,
            version: version.into(),
            source: source.into(),
            main: main.into(),
            head: head.into(),
            base: base.into(),
            reviewer: reviewer.into(),
            pr: optional_id(p, "pullRequest")?,
            pr_ci: ci,
            pr_jobs,
            final_ci,
            release_workflow,
            platform: platform.into(),
            assets,
        };
        for expected in [plan.binary(), plan.archive()] {
            require(
                plan.assets.contains(&expected),
                format!("assets must include {expected}."),
            )?;
        }
        Ok(plan)
    }

    fn tag(&self) -> String {
        format!("v{}", self.version)
    }
    fn tag_ref(&self) -> String {
        format!("refs/tags/{}", self.tag())
    }
    fn source_branch(&self) -> &str {
        &self.source["refs/heads/".len()..]
    }
    fn main_branch(&self) -> &str {
        &self.main["refs/heads/".len()..]
    }

    fn ci_policy(&self, policy: &Value) -> Result<(u64, u64)> {
        let github = &policy["github"];
        let repository = positive(&github["repositoryId"]).ok_or_else(|| {
            GatewayError(
                "Commit a GitHub provider in levels.release.github on the trusted main parent."
                    .into(),
            )
        })?;
        let workflow = self.final_ci.ok_or_else(|| {
            GatewayError("The CI release policy requires an approved finalCiWorkflow.".into())
        })?;
        require(
            github["workflowId"] == workflow
                && github["branch"] == self.main_branch()
                && field(github, "repository")?.eq_ignore_ascii_case(&self.repository),
            "The trusted GitHub release provider must match the approved repository, main branch and finalCiWorkflow.",
        )?;
        Ok((repository, workflow))
    }

    fn binary(&self) -> String {
        let ext = if self.platform == "win32-x64" {
            ".exe"
        } else {
            ""
        };
        format!("zodchi-{}{ext}", self.platform)
    }

    fn archive(&self) -> String {
        format!("zodchi-{}.bundle.json.gz", self.platform)
    }

    fn actions(&self) -> Value {
        json!([
            { "step": PR, "source": self.source, "base": self.main, "head": self.head, "number": self.pr },
            { "step": REVIEW, "reviewer": self.reviewer, "workflows": self.pr_ci, "jobs": self.pr_jobs },
            { "step": MERGE, "method": "squash", "parent": self.base, "treeFrom": self.head },
            { "step": VERIFY, "commit": "resulting squash commit", "finalCiWorkflow": self.final_ci },
            { "step": TAG, "tag": self.tag(), "annotated": true },
            { "step": RELEASE, "workflow": self.release_workflow, "assets": self.assets },
            { "step": INSTALL, "platform": self.platform, "archive": self.archive(), "binary": self.binary(),
              "destination": "isolated release home in the run journal", "expectedVersion": self.version }
        ])
    }
}

pub(crate) fn dry_run(raw: &Value) -> Result<Exit> {
    let plan = Plan::parse(raw)?;
    Ok(Exit {
        code: 0,
        result: json!({ "workflow": NAME, "status": "planned",
        "repository": plan.repository, "argsSha256": input_common::args_digest(raw), "steps": plan.actions() }),
    })
}

fn release_lock(home: &Path, repository: &str) -> Result<fs::File> {
    let dir = journal::flows_dir(home);
    fs::create_dir_all(&dir)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!(".release-sequence-{}.lock", sha256_hex(repository))))?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn start(raw: &Value, launch: Option<Launch>) -> Result<Exit> {
    let plan = Plan::parse(raw)?;
    let home = std::path::absolute(Config::new(None)?.home)?;
    let repo = fs::canonicalize(&plan.repo)?;
    let journal = {
        let _lock = release_lock(&home, &plan.repository)?;
        for entry in fs::read_dir(journal::flows_dir(&home))? {
            let entry = entry?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            let Ok((_, run)) = Journal::open(&home, &id) else {
                continue;
            };
            if run["workflow"] == NAME
                && run["repository"] == plan.repository
                && run["releaseVersion"] == plan.version
            {
                return fail(format!(
                    "Release already has run {id}. Use zodchi flow {NAME} --resume {id}."
                ));
            }
        }
        let id = journal::new_run_id();
        let run = json!({
            "workflow": NAME, "version": VERSION, "release": env!("CARGO_PKG_VERSION"),
            "runId": id, "createdAt": iso(), "repo": repo, "repository": plan.repository,
            "releaseVersion": plan.version, "head": plan.head, "base": plan.base,
            "inputs": { "args": raw, "argsSha256": input_common::args_digest(raw) }
        });
        (id.clone(), Journal::create(&home, &id, &run)?)
    };
    match launch {
        Some(launch) => launch(&journal.1, &journal.0),
        None => resume(&journal.0, None, None),
    }
}

pub(crate) fn resume(id: &str, given: Option<&Value>, rerun: Option<&str>) -> Result<Exit> {
    require(
        rerun.is_none(),
        "Resume release-sequence without --rerun. Unknown effects require reconciliation.",
    )?;
    let home = std::path::absolute(Config::new(None)?.home)?;
    let (mut journal, run) = Journal::open(&home, id)?;
    let args = &run["inputs"]["args"];
    require(
        run["workflow"] == NAME
            && run["version"] == VERSION
            && run["runId"] == id
            && run["inputs"]["argsSha256"] == input_common::args_digest(args)
            && given.is_none_or(|given| input_common::args_match(&run["inputs"], given)),
        "The release sequence arguments do not match the saved approval.",
    )?;
    let plan = Plan::parse(args)?;
    let repo = fs::canonicalize(&plan.repo)?;
    require(
        run["repo"] == json!(repo)
            && run["repository"] == plan.repository
            && run["releaseVersion"] == plan.version,
        "The release checkout or target changed since the run was pinned.",
    )?;
    let _lock = journal.lock()?;
    let _release = release_lock(&home, &plan.repository)?;
    journal.load()?;
    if let Some(result) = journal.read_value("result.json") {
        require(
            journal::finished_event(journal.events(), Some(&result)).is_some(),
            "The release result has no matching completion record.",
        )?;
        return Ok(Exit {
            code: if result["verdict"] == "passed" { 0 } else { 2 },
            result,
        });
    }
    let tools = Native {
        plan: &plan,
        repo,
        home,
        cli: env::current_exe()?,
    };
    execute(&mut journal, id, &plan, &tools)
}

pub(crate) fn status(run: &Value, events: &[Value], out: &mut Value) {
    for key in ["repository", "releaseVersion", "head", "base"] {
        out[key] = run[key].clone();
    }
    out["receipts"] = json!(events
        .iter()
        .filter(|row| row["kind"] == "receipt")
        .filter_map(|row| Some((row["step"].as_str()?, &row["evidence"])))
        .collect::<BTreeMap<_, _>>());
    out["pendingEffects"] = json!(events
        .iter()
        .filter(|row| row["kind"] == "effect")
        .filter(|row| !events
            .iter()
            .any(|done| done["kind"] == "receipt" && done["step"] == row["step"]))
        .map(|row| &row["step"])
        .collect::<Vec<_>>());
    if let Some(next) = journal::last_state_event(events)
        .filter(|e| e["kind"] == "stop")
        .and_then(|e| e.get("evidence"))
    {
        out["neededEvidence"] = next.clone();
    }
}

fn array<'a>(value: &'a Value, what: &str) -> Result<&'a [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| GatewayError(format!("Malformed {what} evidence.")))
}

fn parse_json(text: &str, what: &str) -> Result<Value> {
    serde_json::from_str(text)
        .map_err(|error| GatewayError(format!("Invalid {what} JSON: {error}")))
}

#[derive(Debug)]
struct Pull {
    number: u64,
    head: String,
    source: String,
    main: String,
    source_repo: String,
    base_repo: String,
    author: String,
    body: String,
    state: String,
    merge: Option<String>,
    draft: bool,
}

#[derive(Clone)]
struct Tag {
    object: String,
    commit: String,
}

#[derive(Clone)]
struct Asset {
    id: u64,
    digest: String,
    size: u64,
}

struct Published {
    id: u64,
    assets: BTreeMap<String, Asset>,
}

struct Verification {
    id: String,
    policy: Value,
}

trait Adapter {
    fn preflight(&self) -> Result<()>;
    fn tip(&self, reference: &str) -> Result<String>;
    fn reviewed_tree(&self) -> Result<String>;
    fn pulls(&self) -> Result<Vec<Pull>>;
    fn create_pull(&self, marker: &str) -> Result<()>;
    fn approval(&self, pr: &Pull) -> Result<Value>;
    fn ci(
        &self,
        workflow: u64,
        head: &str,
        event: &str,
        branch: &str,
        pr: Option<&Pull>,
    ) -> Result<Value>;
    fn squash(&self, pr: &Pull) -> Result<String>;
    fn validate_merge(&self, commit: &str, tree: &str) -> Result<()>;
    fn verification(&self, commit: &str) -> Result<Verification>;
    fn verify(&self, id: &str) -> Result<()>;
    fn verify_ci(&self, id: &str) -> Result<Exit>;
    fn receipt(&self, commit: &str, tree: &str, id: &str) -> Result<Value>;
    fn tag(&self) -> Result<Option<Tag>>;
    fn make_tag(&self, commit: &str) -> Result<String>;
    fn push_tag(&self, object: &str) -> Result<()>;
    fn release(&self) -> Result<Published>;
    fn download(&self, asset: &str, dir: &Path) -> Result<()>;
    fn install(&self, archive: &Path, digest: &str, home: &Path) -> Result<()>;
    fn installed(&self, home: &Path, asset: &Asset) -> Result<Option<Value>>;
}

struct Sequence<'a> {
    journal: &'a mut Journal,
    id: &'a str,
    plan: &'a Plan,
    tools: &'a dyn Adapter,
    step: &'static str,
    needed: Value,
}

fn execute(journal: &mut Journal, id: &str, plan: &Plan, tools: &dyn Adapter) -> Result<Exit> {
    let mut run = Sequence {
        journal,
        id,
        plan,
        tools,
        step: PR,
        needed: Value::Null,
    };
    let verdict = run.advance();
    let target = json!({ "repository": plan.repository, "releaseVersion": plan.version,
        "head": plan.head, "base": plan.base });
    let mut result =
        json!({ "runId": id, "workflow": NAME, "tag": plan.tag(), "journal": run.journal.dir });
    status(&target, run.journal.events(), &mut result);
    if let Err(GatewayError(reason)) = verdict {
        run.journal.append(
            json!({ "kind": "stop", "step": run.step, "stoppedAt": run.step,
            "what": reason, "evidence": run.needed }),
        )?;
        result["verdict"] = json!("stopped");
        result["stoppedAt"] = json!(run.step);
        result["infra"] = json!(reason);
        result["neededEvidence"] = run.needed;
        return Ok(Exit { code: 2, result });
    }
    result["verdict"] = json!("passed");
    run.journal
        .append(json!({ "kind": "finished", "step": INSTALL, "verdict": "passed" }))?;
    run.journal.write_value("result.json", &result)?;
    Ok(Exit { code: 0, result })
}

impl Sequence<'_> {
    fn record(&self, kind: &str) -> Option<Value> {
        self.journal
            .last(kind, self.step, 1)
            .map(|row| row["evidence"].clone())
    }

    fn event(&mut self, kind: &str, evidence: Value) -> Result<()> {
        self.journal
            .append(json!({ "kind": kind, "step": self.step, "attempt": 1, "evidence": evidence }))
    }

    fn finish_step(&mut self, evidence: Value) -> Result<()> {
        match self.record("receipt") {
            Some(saved) => require(
                saved == evidence,
                format!("{} evidence differs from its saved receipt.", self.step),
            ),
            None => self.event("receipt", evidence),
        }
    }

    fn begin_effect(&mut self, evidence: Value) -> Result<()> {
        match self.record("intent") {
            Some(saved) => require(
                saved == evidence,
                format!("{} no longer matches its saved intent.", self.step),
            )?,
            None => self.event("intent", evidence.clone())?,
        }
        self.event("effect", evidence)
    }

    fn tip_is(&self, reference: &str, expected: &str) -> Result<()> {
        let current = self.tools.tip(reference)?;
        require(
            current == expected,
            format!("{reference} is {current}. Expected {expected}."),
        )
    }

    fn same_pull(&self, number: Option<u64>) -> Result<Option<Pull>> {
        let mut pulls = self.tools.pulls()?;
        require(
            pulls.len() <= 1,
            "Multiple pull requests use this source branch. Resolve the ambiguity before resuming.",
        )?;
        let Some(pr) = pulls.pop() else {
            return Ok(None);
        };
        let p = self.plan;
        require(
            number.is_none_or(|n| n == pr.number)
                && pr.source == p.source_branch()
                && pr.main == p.main_branch()
                && pr.head == p.head
                && pr.source_repo.eq_ignore_ascii_case(&p.repository)
                && pr.base_repo.eq_ignore_ascii_case(&p.repository),
            format!(
                "Pull request #{} does not match the pinned number, repositories, refs and head.",
                pr.number
            ),
        )?;
        Ok(Some(pr))
    }

    fn pull(&mut self, merging: bool) -> Result<Pull> {
        let p = self.plan;
        let saved = self.record("receipt");
        let number = saved.as_ref().and_then(|r| positive(&r["number"])).or(p.pr);
        let marker = format!("<!-- zodchi release-sequence {} -->", self.id);
        let mut pr = self.same_pull(number)?;
        if pr.is_none() {
            require(number.is_none(), "The pinned pull request is missing.")?;
            require(
                self.record("effect").is_none(),
                "Pull request creation is unresolved. Find the pull request with this run's marker and resume.",
            )?;
            self.tip_is(&p.main, &p.base)?;
            self.tip_is(&p.source, &p.head)?;
            self.begin_effect(
                json!({ "marker": marker, "head": p.head, "source": p.source, "base": p.main }),
            )?;
            self.tools.create_pull(&marker)?;
            boundary::cut("release-sequence pull request");
            pr = self.same_pull(None)?;
        }
        let pr = pr.ok_or_else(|| {
            GatewayError("Pull request creation has no matching remote receipt yet.".into())
        })?;
        if self.record("effect").is_some() {
            require(
                pr.body.lines().any(|line| line.trim() == marker),
                "A pull request exists without this run's creation marker. Resolve the unknown creation outcome.",
            )?;
        }
        require(
            !pr.draft && (pr.state == "open" || (merging && pr.merge.is_some())),
            format!(
                "Pull request #{} must be open and ready before a merge is attempted.",
                pr.number
            ),
        )?;
        self.finish_step(json!({ "number": pr.number, "head": pr.head, "baseRef": p.main, "sourceRef": p.source }))?;
        Ok(pr)
    }

    fn merge(&mut self, pr: Pull, tree: &str, merging: bool) -> Result<String> {
        let p = self.plan;
        let number = pr.number;
        let pr = if merging {
            self.step = MERGE;
            pr
        } else {
            self.step = REVIEW;
            let approval = self.tools.approval(&pr)?;
            let mut checks = Vec::new();
            for &workflow in &p.pr_ci {
                checks.push(self.tools.ci(
                    workflow,
                    &p.head,
                    "pull_request",
                    p.source_branch(),
                    Some(&pr),
                )?);
            }
            let review =
                json!({ "number": number, "head": p.head, "review": approval, "ci": checks });
            // Before a merge effect exists, a newly observed review or CI attempt
            // can supersede the previous observation. The merge intent stays pinned.
            if self.record("receipt").as_ref() != Some(&review) {
                self.event("receipt", review)?;
            }

            self.step = MERGE;
            require(
                self.tools.tag()?.is_none(),
                format!("{} already exists before the approved merge.", p.tag()),
            )?;
            self.tip_is(&p.source, &p.head)?;
            self.tip_is(&p.main, &p.base)?;
            let current = self.same_pull(Some(number))?.ok_or_else(|| {
                GatewayError(format!("Pull request #{number} disappeared before merge."))
            })?;
            require(
                current.state == "open" && !current.draft && current.merge.is_none(),
                format!("Pull request #{number} changed before merge."),
            )?;
            self.begin_effect(
                json!({ "number": number, "head": p.head, "parent": p.base, "tree": tree }),
            )?;
            let commit = self.tools.squash(&current)?;
            self.event("observed", json!({ "commit": commit }))?;
            boundary::cut("release-sequence squash merge");
            self.same_pull(Some(number))?
                .ok_or_else(|| GatewayError("The merge has no pull request receipt yet.".into()))?
        };
        let expected = json!({ "number": number, "head": p.head, "parent": p.base, "tree": tree });
        require(
            self.record("intent").as_ref() == Some(&expected)
                && self.record("effect").as_ref() == Some(&expected),
            "The squash target no longer matches the saved merge intent and effect.",
        )?;
        let commit = pr.merge.ok_or_else(|| GatewayError(format!(
            "The squash outcome for #{number} is unresolved. Confirm its merged commit in GitHub and resume. The merge will not be repeated."
        )))?;
        require(
            sha(&commit)
                && commit != p.head
                && commit != p.base
                && self
                    .record("observed")
                    .is_none_or(|e| e["commit"] == commit),
            "The merged commit differs from the expected squash outcome.",
        )?;
        self.tip_is(&p.main, &commit)?;
        self.tools.validate_merge(&commit, tree)?;
        self.finish_step(
            json!({ "number": number, "commit": commit, "parent": p.base, "tree": tree }),
        )?;
        Ok(commit)
    }

    fn verify_release(&mut self, commit: &str, tree: &str) -> Result<()> {
        self.step = VERIFY;
        let p = self.plan;
        let pinned = match self.record("intent") {
            Some(prior) => prior,
            None => {
                let verification = self.tools.verification(commit)?;
                let pinned = json!({ "runId": verification.id, "policy": verification.policy,
                    "commit": commit, "tree": tree });
                self.event("intent", pinned.clone())?;
                pinned
            }
        };
        require(
            pinned["commit"] == commit && pinned["tree"] == tree,
            "The final verification target changed.",
        )?;
        let id = field(&pinned, "runId")?;
        self.needed = json!({ "commit": commit, "tree": tree, "verificationRunId": id,
            "policy": pinned["policy"] });
        let policy = &pinned["policy"];
        let saved = self.tools.receipt(commit, tree, id);
        let (receipt, ci) = match policy["run"].as_str() {
            Some("local") => {
                let receipt = if self.record("receipt").is_none() && saved.is_err() {
                    if self.record("effect").is_none() {
                        self.event("effect", pinned.clone())?;
                    }
                    self.tools.verify(id)?;
                    self.tools.receipt(commit, tree, id)
                } else {
                    saved
                };
                (receipt?, Value::Null)
            }
            Some("ci") => {
                let (repository, workflow) = p.ci_policy(policy)?;
                self.needed = json!({ "commit": commit, "tree": tree, "ref": p.main, "event": "push",
                    "workflowId": workflow, "verificationRunId": id, "policy": policy });
                let receipt = if saved.is_err() {
                    let observed = self.tools.verify_ci(id)?;
                    if observed.code != 0 {
                        self.needed["verificationVerdict"] = observed.result["verdict"].clone();
                        self.needed["ciEvidence"] = observed.result["ciEvidence"].clone();
                        return fail(observed.result["infra"].as_str().unwrap_or(
                            "The linked CI verifier has no passing result. Inspect its journal and resume the sequence.",
                        ));
                    }
                    self.tools.receipt(commit, tree, id)?
                } else {
                    saved?
                };
                let ci = self
                    .tools
                    .ci(workflow, commit, "push", p.main_branch(), None)?;
                self.needed["remoteCi"] = ci.clone();
                let run = &receipt["ciEvidence"]["run"];
                require(
                    ci["repositoryId"] == repository
                        && run["repository"]["id"] == repository
                        && run["head_repository"]["id"] == repository
                        && run["workflow_id"] == workflow
                        && run["head_sha"] == commit
                        && run["head_branch"] == p.main_branch()
                        && run["event"] == "push"
                        && positive(&run["id"]).is_some()
                        && run["id"] == ci["runId"]
                        && run["run_attempt"] == ci["attempt"]
                        && run["run_number"] == ci["runNumber"],
                    "The authoritative release receipt does not cover the current GitHub workflow run and attempt.",
                )?;
                (receipt, ci)
            }
            _ => return fail("The release verifier returned an unknown policy."),
        };
        require(
            receipt["runId"] == id
                && receipt["commit"] == commit
                && receipt["tree"] == tree
                && receipt["releasePlan"] == *policy,
            "The release receipt does not match the pinned verification run, target and release policy.",
        )?;
        self.finish_step(json!({ "verification": receipt, "remoteCi": ci }))?;
        self.needed = Value::Null;
        Ok(())
    }

    fn tag_release(&mut self, commit: &str) -> Result<Tag> {
        self.step = TAG;
        self.tip_is(&self.plan.main, commit)?;
        let remote = self.tools.tag()?;
        let pending = self.record("effect");
        let tag = match (remote, pending.as_ref()) {
            (Some(tag), _) => {
                require(
                    tag.commit == commit
                        && self
                            .record("intent")
                            .is_none_or(|e| e["object"] == tag.object),
                    format!(
                        "{} points to a different tag object or commit.",
                        self.plan.tag()
                    ),
                )?;
                tag
            }
            (None, None) if self.record("receipt").is_none() => {
                let object = match self.record("intent") {
                    Some(intent) => field(&intent, "object")?.to_owned(),
                    None => self.tools.make_tag(commit)?,
                };
                self.begin_effect(
                    json!({ "tag": self.plan.tag(), "object": object, "commit": commit }),
                )?;
                self.tools.push_tag(&object)?;
                boundary::cut("release-sequence annotated tag");
                self.tools
                    .tag()?
                    .filter(|tag| tag.commit == commit && tag.object == object)
                    .ok_or_else(|| {
                        GatewayError("Tag push has no matching annotated tag receipt yet.".into())
                    })?
            }
            (None, _) => {
                return fail(
                    "The annotated tag is absent. Confirm the recorded push outcome before resuming.",
                );
            }
        };
        self.finish_step(
            json!({ "tag": self.plan.tag(), "object": tag.object, "commit": tag.commit }),
        )?;
        Ok(tag)
    }

    fn publication(&mut self, commit: &str, tag: &Tag) -> Result<Published> {
        self.step = RELEASE;
        let p = self.plan;
        let workflow = self
            .tools
            .ci(p.release_workflow, commit, "push", &p.tag(), None)?;
        let release = self.tools.release()?;
        require(
            release.assets.keys().eq(p.assets.iter()),
            "The published asset names differ from the owner-approved set.",
        )?;
        let dir = self.journal.file("downloads");
        fs::create_dir_all(&dir)?;
        for name in [p.archive(), p.binary()] {
            let path = dir.join(&name);
            if !path.try_exists()? {
                self.tools.download(&name, &dir)?;
            }
            check_asset(&path, &release.assets[&name])?;
        }
        let assets = release
            .assets
            .iter()
            .map(|(name, a)| {
                (
                    name,
                    json!({
                        "id": a.id, "sha256": a.digest, "size": a.size,
                    }),
                )
            })
            .collect::<BTreeMap<_, _>>();
        self.finish_step(
            json!({ "id": release.id, "workflow": workflow, "commit": commit,
            "tag": p.tag(), "tagObject": tag.object, "assets": assets }),
        )?;
        Ok(release)
    }

    fn install_release(&mut self, commit: &str, tag: &Tag, release: &Published) -> Result<()> {
        self.step = INSTALL;
        let p = self.plan;
        self.tip_is(&p.main, commit)?;
        require(
            self.tools
                .tag()?
                .is_some_and(|current| current.object == tag.object && current.commit == commit),
            "The annotated tag changed before installation.",
        )?;
        let local = self.journal.file("local-install");
        let archive = self.journal.file("downloads").join(p.archive());
        let archive_asset = &release.assets[&p.archive()];
        let binary_asset = &release.assets[&p.binary()];
        let pending = self.record("effect");
        let installed = if pending.is_some() {
            self.tools.installed(&local, binary_asset)?
        } else {
            require(
                !local.try_exists()?,
                "The isolated install directory already exists without a recorded installation intent.",
            )?;
            check_asset(&archive, archive_asset)?;
            self.begin_effect(
                json!({ "version": p.version, "home": local, "sha256": archive_asset.digest }),
            )?;
            self.tools
                .install(&archive, &archive_asset.digest, &local)?;
            boundary::cut("release-sequence install release");
            self.tools.installed(&local, binary_asset)?
        };
        let evidence = installed.ok_or_else(|| GatewayError(
            "Installation is unresolved. Inspect the recorded isolated home and managed launcher before resuming. Installation will not be repeated.".into()))?;
        self.finish_step(evidence)
    }

    fn advance(&mut self) -> Result<()> {
        let p = self.plan;
        self.tools.preflight()?;
        let merging = self.journal.last("effect", MERGE, 1).is_some();
        if !merging {
            self.tip_is(&p.main, &p.base)?;
            self.tip_is(&p.source, &p.head)?;
            require(
                self.tools.tag()?.is_none(),
                format!("{} already exists before the approved merge.", p.tag()),
            )?;
        }
        let tree = self.tools.reviewed_tree()?;
        let pr = self.pull(merging)?;
        let commit = self.merge(pr, &tree, merging)?;
        self.verify_release(&commit, &tree)?;
        let tag = self.tag_release(&commit)?;
        let release = self.publication(&commit, &tag)?;
        self.install_release(&commit, &tag, &release)
    }
}

fn check_asset(path: &Path, asset: &Asset) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    require(
        meta.is_file() && meta.len() == asset.size,
        format!(
            "Asset {} has the wrong size or is not a regular file.",
            path.display()
        ),
    )?;
    require(
        sha256_hex(fs::read(path)?) == asset.digest,
        format!(
            "SHA-256 mismatch for {}. Inspect the saved download and release metadata.",
            path.display()
        ),
    )
}

struct Native<'a> {
    plan: &'a Plan,
    repo: PathBuf,
    home: PathBuf,
    cli: PathBuf,
}

impl Native<'_> {
    fn command(
        &self,
        program: &Path,
        args: &[&str],
        input: &[u8],
        home: Option<&Path>,
        timeout: u64,
    ) -> Result<String> {
        let mut command = command_without_window(program);
        command
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        ] {
            command.env_remove(key);
        }
        if let Some(home) = home {
            command.env("ZODCHI_HOME", home);
        }
        let action = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let output = process_run(command, input, &self.repo, Duration::from_secs(timeout))
            .map_err(|error| {
                GatewayError(format!(
                    "Could not start {} {action}: {error}",
                    program.display()
                ))
            })?;
        require(
            !output.timed_out && output.code == Some(0),
            format!(
                "{} {action} failed (exit {:?}, timed out {}). Inspect the pinned target before resuming.",
                program.display(),
                output.code,
                output.timed_out
            ),
        )?;
        String::from_utf8(output.stdout).map_err(|_| {
            GatewayError(format!(
                "Invalid output from {} {action}.",
                program.display()
            ))
        })
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.command(Path::new("git"), args, &[], None, 180)
    }

    fn gh(&self, args: &[&str], input: &[u8]) -> Result<String> {
        self.command(Path::new("gh"), args, input, None, 300)
    }

    fn api(
        &self,
        route: &str,
        method: &str,
        payload: Option<Value>,
        paginated: bool,
    ) -> Result<Value> {
        let endpoint = format!("repos/{}/{route}", self.plan.repository);
        let mut args = vec![
            "api",
            "--hostname",
            "github.com",
            "--method",
            method,
            &endpoint,
        ];
        let input = if let Some(payload) = payload {
            args.extend(["--input", "-"]);
            payload.to_string()
        } else {
            String::new()
        };
        if paginated {
            args.extend(["--paginate", "--slurp"]);
        }
        let output = self
            .gh(&args, input.as_bytes())
            .map_err(|error| GatewayError(format!("GitHub {method} {endpoint}: {}", error.0)))?;
        parse_json(&output, "GitHub API")
    }

    fn refs(&self, patterns: &[&str]) -> Result<BTreeMap<String, String>> {
        let mut args = vec!["ls-remote", "origin"];
        args.extend_from_slice(patterns);
        let output = self.git(&args)?;
        let mut refs = BTreeMap::new();
        for line in output.lines() {
            let (oid, name) = line
                .split_once('\t')
                .ok_or_else(|| GatewayError("Malformed ls-remote evidence.".into()))?;
            require(
                sha(oid)
                    && patterns.contains(&name)
                    && refs.insert(name.to_owned(), oid.to_owned()).is_none(),
                "Ambiguous ls-remote evidence.",
            )?;
        }
        Ok(refs)
    }

    fn fetch_object(&self, oid: &str) -> Result<()> {
        require(sha(oid), "Invalid remote Git object ID.")?;
        self.git(&[
            "fetch",
            "--no-tags",
            "--no-prune",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--refmap=",
            "origin",
            oid,
        ])?;
        Ok(())
    }
}

fn origin_matches(url: &str, repo: &str) -> bool {
    let path = url.strip_prefix("https://github.com/").or_else(|| {
        if let Some(authority) = url.strip_prefix("ssh://") {
            authority.strip_prefix("git@")?.strip_prefix("github.com/")
        } else {
            url.strip_prefix("git@")?.strip_prefix("github.com:")
        }
    });
    path.is_some_and(|p| {
        p.strip_suffix(".git")
            .unwrap_or(p)
            .eq_ignore_ascii_case(repo)
    })
}

fn supported_platform() -> Option<&'static str> {
    match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => Some("win32-x64"),
        ("linux", "x86_64") => Some("linux-x64"),
        ("macos", "x86_64") => Some("darwin-x64"),
        ("macos", "aarch64") => Some("darwin-arm64"),
        _ => None,
    }
}

fn pull_from(row: &Value) -> Result<Pull> {
    let required =
        |s: &Value, what: &str| positive(s).ok_or_else(|| GatewayError(format!("Missing {what}.")));
    let merge = if row["merged_at"].is_null() {
        None
    } else {
        let oid = field(row, "merge_commit_sha")?;
        require(
            sha(oid) && row["merged_at"].is_string(),
            "Malformed merged pull request evidence.",
        )?;
        Some(oid.to_owned())
    };
    Ok(Pull {
        number: required(&row["number"], "pull request number")?,
        head: field(&row["head"], "sha")?.to_owned(),
        source: field(&row["head"], "ref")?.to_owned(),
        main: field(&row["base"], "ref")?.to_owned(),
        source_repo: field(&row["head"]["repo"], "full_name")?.to_owned(),
        base_repo: field(&row["base"]["repo"], "full_name")?.to_owned(),
        author: field(&row["user"], "login")?.to_owned(),
        body: row["body"].as_str().unwrap_or_default().to_owned(),
        state: field(row, "state")?.to_owned(),
        merge,
        draft: row["draft"]
            .as_bool()
            .ok_or_else(|| GatewayError("Missing pull request draft state.".into()))?,
    })
}

fn actions_rows<'a>(pages: &'a Value, key: &str) -> Result<Vec<&'a Value>> {
    let pages = array(pages, "Actions pages")?;
    let total = pages.first().and_then(|page| page["total_count"].as_u64());
    let mut rows = Vec::new();
    let mut ids = BTreeSet::new();
    for page in pages {
        require(
            page["total_count"].as_u64() == total,
            format!("The Actions {key} count changed during pagination."),
        )?;
        for row in array(&page[key], key)? {
            require(
                positive(&row["id"]).is_some_and(|id| ids.insert(id)),
                format!("Missing or duplicate Actions ID in {key}."),
            )?;
            rows.push(row);
        }
    }
    require(
        total == Some(rows.len() as u64),
        format!("Incomplete Actions {key} listing."),
    )?;
    Ok(rows)
}

fn ci_evidence(
    pages: &Value,
    repository: &str,
    workflow: u64,
    head: &str,
    event: &str,
    branch: &str,
    pr: Option<&Pull>,
) -> Result<Value> {
    let mut matching = Vec::new();
    for row in actions_rows(pages, "workflow_runs")? {
        let repository_id = positive(&row["repository"]["id"]);
        if row["workflow_id"] != workflow
            || row["head_sha"] != head
            || row["event"] != event
            || row["head_branch"] != branch
            || repository_id.is_none()
            || repository_id != positive(&row["head_repository"]["id"])
            || ![&row["repository"], &row["head_repository"]]
                .into_iter()
                .all(|repo| {
                    repo["full_name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(repository))
                })
        {
            continue;
        }
        if let Some(pr) = pr {
            if !array(&row["pull_requests"], "workflow pull requests")?
                .iter()
                .any(|link| {
                    link["number"] == pr.number
                        && link["head"]["sha"] == head
                        && link["head"]["ref"] == pr.source
                        && link["base"]["ref"] == pr.main
                        && link["head"]["repo"]["id"] == row["repository"]["id"]
                        && link["base"]["repo"]["id"] == row["repository"]["id"]
                })
            {
                continue;
            }
        }
        let number = positive(&row["run_number"])
            .ok_or_else(|| GatewayError("Missing Actions run number.".into()))?;
        matching.push((number, row));
    }
    matching.sort_by_key(|(number, _)| *number);
    let (number, row) = matching.pop().ok_or_else(|| {
        GatewayError(format!(
            "Need Actions workflow {workflow} for {event} on {branch} at {head}{}.",
            pr.map_or_else(String::new, |p| format!(" on PR #{}", p.number))
        ))
    })?;
    require(
        matching
            .last()
            .is_none_or(|(earlier, _)| *earlier != number),
        format!("Ambiguous Actions run number {number} for workflow {workflow}."),
    )?;
    let id = positive(&row["id"]).ok_or_else(|| GatewayError("Missing Actions run ID.".into()))?;
    let attempt = positive(&row["run_attempt"])
        .ok_or_else(|| GatewayError("Missing Actions run attempt.".into()))?;
    require(
        row["status"] == "completed" && row["conclusion"] == "success",
        format!(
            "Actions workflow {workflow} run {id} attempt {attempt} at {head} has status {} and conclusion {}. Require completed success.",
            row["status"], row["conclusion"]
        ),
    )?;
    Ok(
        json!({ "repository": repository, "repositoryId": row["repository"]["id"],
        "workflowId": workflow, "runId": id, "attempt": attempt,
        "runNumber": number, "head": head, "event": event, "branch": branch,
        "pullRequest": pr.map(|p| p.number), "conclusion": "success" }),
    )
}

fn required_jobs(pages: &Value, run: &Value, names: &BTreeSet<String>) -> Result<Value> {
    let rows = actions_rows(pages, "jobs")?;
    let mut evidence = BTreeMap::new();
    for name in names {
        let mut matching = rows
            .iter()
            .copied()
            .filter(|job| job["name"] == name.as_str());
        let job = matching
            .next()
            .ok_or_else(|| GatewayError(format!("Required PR job {name:?} is missing.")))?;
        require(
            matching.next().is_none()
                && job["run_id"] == run["runId"]
                && job["run_attempt"] == run["attempt"]
                && job["head_sha"] == run["head"]
                && job["status"] == "completed"
                && job["conclusion"] == "success",
            format!("Required PR job {name:?} must have a unique successful result on the exact head in run {} attempt {}.", run["runId"], run["attempt"]),
        )?;
        evidence.insert(
            name,
            json!({ "jobId": job["id"], "conclusion": job["conclusion"] }),
        );
    }
    Ok(json!(evidence))
}

impl Adapter for Native<'_> {
    fn preflight(&self) -> Result<()> {
        let p = self.plan;
        require(
            supported_platform() == Some(p.platform.as_str()),
            format!("Run this release on its approved {} platform.", p.platform),
        )?;
        let top = self.git(&["rev-parse", "--show-toplevel"])?;
        require(
            fs::canonicalize(Path::new(top.trim()))? == self.repo,
            "repo must name the checkout root.",
        )?;
        for args in [
            &["remote", "get-url", "--all", "origin"][..],
            &["remote", "get-url", "--push", "--all", "origin"][..],
        ] {
            let urls = self.git(args)?;
            require(
                origin_matches(urls.trim(), &p.repository),
                "origin fetch and push must each name the pinned GitHub repository.",
            )?;
        }
        let reference = self.git(&["symbolic-ref", "refs/remotes/origin/HEAD"])?;
        require(
            reference.trim() == format!("refs/remotes/origin/{}", p.main_branch()),
            "The local trusted origin/HEAD must symbolically point to the pinned main branch.",
        )?;
        let trust = self.git(&["rev-parse", "--verify", "refs/remotes/origin/HEAD"])?;
        require(
            trust.trim() == p.base,
            "The local trusted origin/HEAD must stay at the approved main parent for this run.",
        )?;
        Target::resolve(&p.base, Some(&self.repo))?;
        let config = self.git(&["show", &format!("{}:{}", p.base, verify::CONFIG)])?;
        let config = parse_json(&config, "trusted verification policy")?;
        let policy = &config["levels"]["release"];
        if policy["run"] == "ci" {
            p.ci_policy(policy)?;
        }
        Ok(())
    }

    fn tip(&self, reference: &str) -> Result<String> {
        self.refs(&[reference])?
            .remove(reference)
            .ok_or_else(|| GatewayError(format!("Remote ref {reference} is missing.")))
    }

    fn reviewed_tree(&self) -> Result<String> {
        let p = self.plan;
        self.fetch_object(&p.head)?;
        self.git(&["merge-base", "--is-ancestor", &p.base, &p.head])
            .map_err(|_| GatewayError("The pinned main commit must be an ancestor of the reviewed head. Update the source and obtain a new approval.".into()))?;
        let tree = self
            .git(&["rev-parse", "--verify", &format!("{}^{{tree}}", p.head)])?
            .trim()
            .to_owned();
        require(sha(&tree), "Could not resolve the reviewed tree.")?;
        Ok(tree)
    }

    fn pulls(&self) -> Result<Vec<Pull>> {
        let p = self.plan;
        let owner = p
            .repository
            .split_once('/')
            .expect("validated repository")
            .0;
        // The validated branch alphabet is URL-safe except separators, which are encoded here.
        let branch = p.source_branch().replace('/', "%2F");
        let route = format!("pulls?state=all&head={owner}%3A{branch}&per_page=100");
        let pages = self.api(&route, "GET", None, true)?;
        let mut pulls = Vec::new();
        for page in array(&pages, "pull request pages")? {
            for row in array(page, "pull request list")? {
                pulls.push(pull_from(row)?);
            }
        }
        Ok(pulls)
    }

    fn create_pull(&self, marker: &str) -> Result<()> {
        let p = self.plan;
        self.api(
            "pulls",
            "POST",
            Some(json!({ "head": p.source_branch(), "base": p.main_branch(),
            "title": format!("Release {}", p.tag()), "body": marker })),
            false,
        )?;
        Ok(())
    }

    fn approval(&self, pr: &Pull) -> Result<Value> {
        let p = self.plan;
        require(
            !pr.author.eq_ignore_ascii_case(&p.reviewer),
            "The PR author cannot provide the independent review.",
        )?;
        let pages = self.api(
            &format!("pulls/{}/reviews?per_page=100", pr.number),
            "GET",
            None,
            true,
        )?;
        let mut latest = None;
        for page in array(&pages, "review pages")? {
            for review in array(page, "reviews")? {
                let state = review["state"].as_str().unwrap_or_default();
                if review["user"]["login"]
                    .as_str()
                    .is_some_and(|login| login.eq_ignore_ascii_case(&p.reviewer))
                    && matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED")
                {
                    let id = positive(&review["id"])
                        .ok_or_else(|| GatewayError("Missing review ID.".into()))?;
                    if latest.is_none_or(|(prior, _)| id > prior) {
                        latest = Some((id, review));
                    }
                }
            }
        }
        let (id, review) = latest.ok_or_else(|| {
            GatewayError(format!(
                "Need approval on PR #{} from {} at {}.",
                pr.number, p.reviewer, p.head
            ))
        })?;
        require(
            review["state"] == "APPROVED"
                && review["commit_id"] == p.head
                && review["submitted_at"].is_string(),
            format!(
                "Review {id} by {} must approve PR #{} at exact head {}.",
                p.reviewer, pr.number, p.head
            ),
        )?;
        Ok(
            json!({ "id": id, "reviewer": p.reviewer, "commit": p.head, "state": "APPROVED",
            "submittedAt": review["submitted_at"] }),
        )
    }

    fn ci(
        &self,
        workflow: u64,
        head: &str,
        event: &str,
        branch: &str,
        pr: Option<&Pull>,
    ) -> Result<Value> {
        let query_branch = branch.replace('/', "%2F");
        let route = format!(
            "actions/workflows/{workflow}/runs?per_page=100&head_sha={head}&event={event}&branch={query_branch}"
        );
        let read_run = || {
            let pages = self.api(&route, "GET", None, true)?;
            ci_evidence(
                &pages,
                &self.plan.repository,
                workflow,
                head,
                event,
                branch,
                pr,
            )
        };
        let mut run = read_run()?;
        if let Some(names) = pr.and_then(|_| self.plan.pr_jobs.get(&workflow)) {
            let route = format!(
                "actions/runs/{}/attempts/{}/jobs?per_page=100",
                run["runId"], run["attempt"],
            );
            let pages = self.api(&route, "GET", None, true)?;
            let jobs = required_jobs(&pages, &run, names)?;
            require(read_run()? == run, "The PR workflow run or attempt changed while reading jobs. Resume to inspect the current attempt.")?;
            run["jobs"] = jobs;
        }
        if event != "push" || Some(workflow) != self.plan.final_ci {
            // Preserve the journal projection for legacy PR and tag receipts.
            run.as_object_mut()
                .expect("Actions run evidence")
                .remove("repositoryId");
        }
        Ok(run)
    }

    fn squash(&self, pr: &Pull) -> Result<String> {
        let response = self.api(
            &format!("pulls/{}/merge", pr.number),
            "PUT",
            Some(json!({ "sha": self.plan.head, "merge_method": "squash" })),
            false,
        )?;
        let oid = field(&response, "sha")?;
        require(
            response["merged"] == true && sha(oid),
            format!(
                "GitHub did not confirm the squash merge of PR #{}.",
                pr.number
            ),
        )?;
        Ok(oid.to_owned())
    }

    fn validate_merge(&self, commit: &str, tree: &str) -> Result<()> {
        self.fetch_object(commit)?;
        let parents = self.git(&["rev-list", "--parents", "-n", "1", commit])?;
        let expected = [commit, &self.plan.base];
        require(
            parents.split_whitespace().eq(expected),
            format!("Squash commit {commit} must have exactly the approved main parent."),
        )?;
        let actual = self.git(&["rev-parse", "--verify", &format!("{commit}^{{tree}}")])?;
        require(
            actual.trim() == tree,
            format!("Squash commit {commit} does not contain the reviewed tree."),
        )
    }

    fn verification(&self, commit: &str) -> Result<Verification> {
        let trust = self.git(&["rev-parse", "--verify", "refs/remotes/origin/HEAD"])?;
        require(
            trust.trim() == self.plan.base,
            "The trusted local origin/HEAD moved from the approved main parent.",
        )?;
        let (id, journal) = verify::release::prepare(commit, Some(&self.repo))?;
        let run = journal
            .read_value("run.json")
            .ok_or_else(|| GatewayError(format!("Missing release verify run {id}.")))?;
        require(
            run["commit"] == commit && run["releasePlan"]["policyCommit"] == trust.trim(),
            "The trusted release policy changed during preparation.",
        )?;
        Ok(Verification {
            id,
            policy: run["releasePlan"].clone(),
        })
    }

    fn verify(&self, id: &str) -> Result<()> {
        let args = ["flow", "verify", "--resume", id];
        self.command(&self.cli, &args, &[], Some(&self.home), 3900)
            .map(|_| ())
            .map_err(|error| GatewayError(format!(
                "Release verification run {id} has not passed. Inspect zodchi flow status {id}. {}", error.0
            )))
    }

    fn verify_ci(&self, id: &str) -> Result<Exit> {
        verify::resume(id, None, None)
    }

    fn receipt(&self, commit: &str, tree: &str, id: &str) -> Result<Value> {
        let receipt = Target::resolve(commit, Some(&self.repo))?.require_receipt(&self.home, id)?;
        require(
            receipt.run_id == id && receipt.commit == commit && receipt.tree == tree
                && receipt.policy_commit == self.plan.base,
            "The authoritative release receipt does not match the pinned run, commit, tree and main parent.",
        )?;
        Ok(receipt.to_json())
    }

    fn tag(&self) -> Result<Option<Tag>> {
        let name = self.plan.tag_ref();
        let peeled = format!("{name}^{{}}");
        let refs = self.refs(&[&name, &peeled])?;
        match (refs.get(&name), refs.get(&peeled)) {
            (None, None) => Ok(None),
            (Some(object), Some(commit)) => {
                self.fetch_object(object)?;
                let raw = self.git(&["cat-file", "tag", object])?;
                let mut lines = raw.lines();
                require(
                    lines.next() == Some(format!("object {commit}").as_str())
                        && lines.next() == Some("type commit")
                        && lines.next() == Some(format!("tag {}", self.plan.tag()).as_str()),
                    "The remote tag is not a direct annotated tag with the expected name.",
                )?;
                Ok(Some(Tag {
                    object: object.clone(),
                    commit: commit.clone(),
                }))
            }
            _ => fail(format!(
                "{name} exists without a matching annotated tag and peeled commit."
            )),
        }
    }

    fn make_tag(&self, commit: &str) -> Result<String> {
        let ident = self.git(&["var", "GIT_COMMITTER_IDENT"])?;
        let tag = self.plan.tag();
        let tagger = ident.trim();
        require(
            !tagger.is_empty() && !tagger.contains(['\r', '\n']),
            "Configure a valid Git tagger identity.",
        )?;
        let body =
            format!("object {commit}\ntype commit\ntag {tag}\ntagger {tagger}\n\nRelease {tag}\n");
        let object = self
            .command(Path::new("git"), &["mktag"], body.as_bytes(), None, 30)?
            .trim()
            .to_owned();
        require(sha(&object), "git mktag did not return a tag object ID.")?;
        Ok(object)
    }

    fn push_tag(&self, object: &str) -> Result<()> {
        self.git(&[
            "-c",
            "remote.origin.mirror=false",
            "push",
            "--porcelain",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "origin",
            &format!("{object}:{}", self.plan.tag_ref()),
        ])?;
        Ok(())
    }

    fn release(&self) -> Result<Published> {
        let tag = self.plan.tag();
        let row = self.api(&format!("releases/tags/{tag}"), "GET", None, false)?;
        require(
            row["tag_name"] == tag
                && row["draft"] == false
                && row["prerelease"] == false
                && row["published_at"].is_string(),
            "Require published stable release metadata for the exact tag.",
        )?;
        let id = positive(&row["id"]).ok_or_else(|| GatewayError("Missing release ID.".into()))?;
        let pages = self.api(
            &format!("releases/{id}/assets?per_page=100"),
            "GET",
            None,
            true,
        )?;
        let mut assets = BTreeMap::new();
        for page in array(&pages, "release asset pages")? {
            for entry in array(page, "release assets")? {
                let name = field(entry, "name")?;
                let digest = field(entry, "digest")?
                    .strip_prefix("sha256:")
                    .filter(|s| hex(s, 64))
                    .ok_or_else(|| {
                        GatewayError(format!("Missing published SHA-256 for {name}."))
                    })?;
                let id = positive(&entry["id"])
                    .ok_or_else(|| GatewayError(format!("Missing asset ID for {name}.")))?;
                let size = positive(&entry["size"])
                    .ok_or_else(|| GatewayError(format!("Invalid size for {name}.")))?;
                require(
                    entry["state"] == "uploaded"
                        && assets
                            .insert(
                                name.to_owned(),
                                Asset {
                                    id,
                                    size,
                                    digest: digest.into(),
                                },
                            )
                            .is_none(),
                    format!("Invalid or duplicate uploaded asset {name}."),
                )?;
            }
        }
        Ok(Published { id, assets })
    }

    fn download(&self, asset: &str, dir: &Path) -> Result<()> {
        let repo = format!("github.com/{}", self.plan.repository);
        let dir = dir
            .to_str()
            .ok_or_else(|| GatewayError("The isolated downloads path must be UTF-8.".into()))?;
        self.gh(
            &[
                "release",
                "download",
                &self.plan.tag(),
                "--repo",
                &repo,
                "--pattern",
                asset,
                "--dir",
                dir,
            ],
            &[],
        )?;
        Ok(())
    }

    fn install(&self, archive: &Path, digest: &str, home: &Path) -> Result<()> {
        let archive = archive
            .to_str()
            .ok_or_else(|| GatewayError("The release archive path must be UTF-8.".into()))?;
        self.command(
            &self.cli,
            &[
                "release",
                "install",
                "--archive",
                archive,
                "--sha256",
                digest,
            ],
            &[],
            Some(home),
            300,
        )?;
        Ok(())
    }

    fn installed(&self, home: &Path, asset: &Asset) -> Result<Option<Value>> {
        let exe = if cfg!(windows) {
            "zodchi.exe"
        } else {
            "zodchi"
        };
        let launcher = home.join("bin").join(exe);
        if !launcher.try_exists()? || !home.join("managed-release.json").try_exists()? {
            return Ok(None);
        }
        check_asset(&launcher, asset)?;
        let report = parse_json(
            &self.command(&launcher, &["release", "current"], &[], Some(home), 30)?,
            "release current",
        )?;
        let binary = home
            .join("releases")
            .join(&self.plan.version)
            .join("bin")
            .join(exe);
        require(
            report["channel"] == "stable"
                && report["version"] == self.plan.version
                && fs::canonicalize(field(&report, "cli")?)? == fs::canonicalize(&binary)?
                && fs::canonicalize(field(&report, "journalHome")?)? == fs::canonicalize(home)?,
            "The isolated managed installation does not report the approved version and binary path.",
        )?;
        check_asset(&binary, asset)?;
        let version = self.command(&binary, &["--version"], &[], Some(home), 30)?;
        require(
            version.trim() == format!("zodchi {}", self.plan.version),
            "The installed executable reports a different version.",
        )?;
        Ok(Some(
            json!({ "version": self.plan.version, "reportedVersion": version.trim(),
            "launcher": launcher, "binary": binary, "sha256": asset.digest, "home": home }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    include!("release_sequence_operator_tests.rs");

    const BASE: &str = "1111111111111111111111111111111111111111";
    const HEAD: &str = "2222222222222222222222222222222222222222";
    const FINAL: &str = "3333333333333333333333333333333333333333";
    const TREE: &str = "4444444444444444444444444444444444444444";
    const ANNOTATION: &str = "5555555555555555555555555555555555555555";
    const ARCHIVE: &str = "zodchi-linux-x64.bundle.json.gz";
    const BINARY: &str = "zodchi-linux-x64";
    const PAYLOAD: &[u8] = b"fake release bytes";

    struct Fixture {
        home: PathBuf,
        plan: Plan,
        journal: Journal,
        remote: Remote,
    }

    impl Fixture {
        fn new() -> Self {
            let home = env::temp_dir().join(journal::new_run_id());
            let raw = json!({ "repo": home, "releasePlan": {
                "approved": true, "approval": "Owner decision 1", "repository": "fixture/repo",
                "version": "1.2.3", "sourceRef": "refs/heads/release/1.2.3", "mainRef": "refs/heads/main",
                "reviewedSha": HEAD, "mainSha": BASE, "reviewer": "reviewer", "prCiWorkflows": [10, 20],
                "finalCiWorkflow": 10, "releaseWorkflow": 30, "platform": "linux-x64", "assets": [ARCHIVE, BINARY]
            }});
            let journal = Journal::create(
                &home,
                "20260101-000000-00000000",
                &json!({ "workflow": NAME }),
            )
            .unwrap();
            Self {
                home,
                plan: Plan::parse(&raw).unwrap(),
                journal,
                remote: Remote::default(),
            }
        }

        fn run(&mut self) -> Exit {
            let _lock = self.journal.lock().unwrap();
            self.journal.load().unwrap();
            execute(
                &mut self.journal,
                "20260101-000000-00000000",
                &self.plan,
                &self.remote,
            )
            .unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.home) {
                eprintln!("could not remove fake release home: {error}");
            }
        }
    }

    #[derive(Default)]
    struct Remote {
        source_drift: Cell<bool>,
        parent_drift: Cell<bool>,
        conflicting_pull: Cell<bool>,
        red: Cell<Option<u64>>,
        ci_policy: Cell<bool>,
        ci_pending: Cell<bool>,
        ci_attempt: Cell<u64>,
        ci_receipt_attempt: Cell<Option<u64>>,
        ci_receipt_repo: Cell<Option<u64>>,
        ci_receipt_commit: Cell<Option<&'static str>>,
        ci_verify_runs: RefCell<Vec<String>>,
        wrong_digest: Cell<bool>,
        lose_create: Cell<bool>,
        lose_merge: Cell<bool>,
        lose_tag: Cell<bool>,
        lose_install: Cell<bool>,
        create_body: RefCell<Option<String>>,
        merged: Cell<bool>,
        tag: RefCell<Option<Tag>>,
        installed: Cell<bool>,
        verified: Cell<bool>,
        effects: RefCell<Vec<&'static str>>,
    }

    impl Remote {
        fn effect(&self, label: &'static str) {
            self.effects.borrow_mut().push(label);
        }

        fn asset() -> Asset {
            Asset {
                id: 80,
                digest: sha256_hex(PAYLOAD),
                size: PAYLOAD.len() as u64,
            }
        }

        fn policy(&self) -> Value {
            if self.ci_policy.get() {
                json!({ "version": 2, "run": "ci", "policyCommit": BASE, "github": {
                    "repository": "fixture/repo", "repositoryId": 71, "workflowId": 10,
                    "workflowPath": ".github/workflows/ci.yml", "branch": "main",
                    "checks": [
                        { "name": "build-windows (push)", "os": "windows", "runnerLabel": "windows-latest", "steps": ["Rust tests"] },
                        { "name": "build-macos (push)", "os": "macos", "runnerLabel": "macos-latest", "steps": ["Rust tests"] },
                        { "name": "build-ubuntu (push)", "os": "linux", "runnerLabel": "ubuntu-latest", "steps": ["Rust tests"] }
                    ]
                }})
            } else {
                json!({ "version": 1, "run": "local", "policyCommit": BASE })
            }
        }

        fn ci_run(&self, attempt: u64) -> Value {
            json!({ "id": 100, "run_number": 7, "run_attempt": attempt, "workflow_id": 10,
                "path": ".github/workflows/ci.yml", "event": "push", "head_branch": "main",
                "head_sha": FINAL, "status": "completed", "conclusion": "success",
                "repository": { "id": 71, "full_name": "fixture/repo" },
                "head_repository": { "id": 71, "full_name": "fixture/repo" } })
        }
    }

    impl Adapter for Remote {
        fn preflight(&self) -> Result<()> {
            Ok(())
        }
        fn tip(&self, reference: &str) -> Result<String> {
            Ok(if reference == "refs/heads/main" {
                if self.merged.get() {
                    FINAL
                } else {
                    BASE
                }
            } else if self.source_drift.get() {
                TREE
            } else {
                HEAD
            }
            .into())
        }
        fn reviewed_tree(&self) -> Result<String> {
            Ok(TREE.into())
        }
        fn pulls(&self) -> Result<Vec<Pull>> {
            Ok(self
                .create_body
                .borrow()
                .iter()
                .map(|body| Pull {
                    number: 9,
                    head: HEAD.into(),
                    source: "release/1.2.3".into(),
                    main: if self.conflicting_pull.get() {
                        "different"
                    } else {
                        "main"
                    }
                    .into(),
                    source_repo: "fixture/repo".into(),
                    base_repo: "fixture/repo".into(),
                    author: "author".into(),
                    body: body.clone(),
                    draft: false,
                    state: if self.merged.get() { "closed" } else { "open" }.into(),
                    merge: self.merged.get().then(|| FINAL.into()),
                })
                .collect())
        }
        fn create_pull(&self, marker: &str) -> Result<()> {
            self.effect("create");
            self.create_body.replace(Some(marker.into()));
            require(!self.lose_create.get(), "lost create response")
        }
        fn approval(&self, _: &Pull) -> Result<Value> {
            Ok(json!({ "id": 19, "commit": HEAD }))
        }
        fn ci(
            &self,
            workflow: u64,
            head: &str,
            event: &str,
            branch: &str,
            pr: Option<&Pull>,
        ) -> Result<Value> {
            require(
                Some(workflow) != self.red.get(),
                format!("CI {workflow} failed"),
            )?;
            assert_eq!(head, if event == "pull_request" { HEAD } else { FINAL });
            assert_eq!(
                pr.map(|pr| pr.number),
                if event == "pull_request" {
                    Some(9)
                } else {
                    None
                }
            );
            Ok(
                json!({ "repositoryId": 71, "workflowId": workflow, "runId": workflow * 10,
                    "runNumber": 7, "attempt": self.ci_attempt.get().max(1),
                    "event": event, "head": head, "branch": branch }),
            )
        }
        fn squash(&self, _: &Pull) -> Result<String> {
            self.effect("merge");
            self.merged.set(true);
            require(!self.lose_merge.get(), "lost merge response")?;
            Ok(FINAL.into())
        }
        fn validate_merge(&self, commit: &str, tree: &str) -> Result<()> {
            assert_eq!((commit, tree), (FINAL, TREE));
            require(!self.parent_drift.get(), "Wrong squash parent")
        }
        fn verification(&self, commit: &str) -> Result<Verification> {
            assert_eq!(commit, FINAL);
            Ok(Verification {
                id: "verify-child".into(),
                policy: self.policy(),
            })
        }
        fn verify(&self, id: &str) -> Result<()> {
            assert_eq!(id, "verify-child");
            self.effect("verify");
            self.verified.set(true);
            Ok(())
        }
        fn verify_ci(&self, id: &str) -> Result<Exit> {
            self.ci_verify_runs.borrow_mut().push(id.to_owned());
            if self.ci_pending.get() {
                let mut run = self.ci_run(self.ci_attempt.get().max(1));
                run["status"] = json!("in_progress");
                run["conclusion"] = Value::Null;
                return Ok(Exit {
                    code: 2,
                    result: json!({ "verdict": "waiting-ci", "runId": id,
                        "infra": "The current attempt has yet to complete.", "ciEvidence": { "run": run }
                    }),
                });
            }
            self.verified.set(true);
            Ok(Exit {
                code: 0,
                result: json!({ "verdict": "passed", "runId": id }),
            })
        }
        fn receipt(&self, commit: &str, tree: &str, id: &str) -> Result<Value> {
            assert_eq!(tree, TREE);
            require(self.verified.get(), "missing authoritative receipt")?;
            let policy = self.policy();
            let mut receipt = json!({ "runId": id, "version": policy["version"], "commit": commit,
                "tree": TREE, "releasePlan": policy, "outcomes": [] });
            if let Some(attempt) = self.ci_receipt_attempt.get() {
                let mut run = self.ci_run(attempt);
                if let Some(repo) = self.ci_receipt_repo.get() {
                    run["repository"]["id"] = json!(repo);
                }
                if let Some(head) = self.ci_receipt_commit.get() {
                    run["head_sha"] = json!(head);
                    receipt["commit"] = json!(head);
                }
                let jobs = policy["github"]["checks"].as_array().unwrap().iter().enumerate()
                    .map(|(index, check)| json!({
                        "id": 1000 + index, "checkRunId": 2000 + index, "run_id": 100,
                        "run_attempt": attempt, "head_sha": receipt["commit"], "name": check["name"],
                        "status": "completed", "conclusion": "success", "labels": [check["runnerLabel"]],
                        "steps": [{ "name": "Rust tests", "number": 1, "status": "completed", "conclusion": "success" }]
                    }))
                    .collect::<Vec<_>>();
                receipt["ciEvidence"] = json!({ "run": run, "jobs": jobs,
                    "commit": { "sha": receipt["commit"], "tree": { "sha": TREE } } });
            }
            Ok(receipt)
        }
        fn tag(&self) -> Result<Option<Tag>> {
            Ok(self.tag.borrow().clone())
        }
        fn make_tag(&self, commit: &str) -> Result<String> {
            assert_eq!(commit, FINAL);
            Ok(ANNOTATION.into())
        }
        fn push_tag(&self, object: &str) -> Result<()> {
            self.effect("push");
            self.tag.replace(Some(Tag {
                object: object.into(),
                commit: FINAL.into(),
            }));
            require(!self.lose_tag.get(), "lost tag response")
        }
        fn release(&self) -> Result<Published> {
            let mut archive = Self::asset();
            archive.id += 1;
            if self.wrong_digest.get() {
                archive.digest = "a".repeat(64);
            }
            Ok(Published {
                id: 90,
                assets: BTreeMap::from([(ARCHIVE.into(), archive), (BINARY.into(), Self::asset())]),
            })
        }
        fn download(&self, asset: &str, dir: &Path) -> Result<()> {
            fs::write(dir.join(asset), PAYLOAD)?;
            Ok(())
        }
        fn install(&self, archive: &Path, digest: &str, home: &Path) -> Result<()> {
            self.effect("install");
            assert_eq!(digest, sha256_hex(fs::read(archive)?));
            fs::create_dir(home)?;
            self.installed.set(true);
            require(!self.lose_install.get(), "lost install response")
        }
        fn installed(&self, _: &Path, _: &Asset) -> Result<Option<Value>> {
            Ok(self
                .installed
                .get()
                .then(|| json!({ "version": "1.2.3", "reportedVersion": "zodchi 1.2.3" })))
        }
    }

    #[test]
    fn reconciliation_is_evidence_based_after_each_ambiguous_effect() {
        let mut fixture = Fixture::new();
        fixture.remote.lose_create.set(true);
        fixture.remote.lose_merge.set(true);
        fixture.remote.lose_tag.set(true);
        fixture.remote.lose_install.set(true);
        for expected in [PR, MERGE, TAG, INSTALL] {
            let result = fixture.run();
            assert_eq!(result.code, 2);
            assert_eq!(result.result["stoppedAt"], expected);
        }
        let result = fixture.run();
        assert_eq!(result.code, 0);
        assert_eq!(
            result.result["receipts"][INSTALL]["reportedVersion"],
            "zodchi 1.2.3"
        );
        assert_eq!(
            result.result["receipts"][VERIFY]["verification"]["commit"],
            FINAL
        );
        assert_eq!(
            &*fixture.remote.effects.borrow(),
            &["create", "merge", "verify", "push", "install"]
        );
        assert_eq!(result.result["pendingEffects"], json!([]));
    }

    #[test]
    fn an_unresolved_absent_tag_or_install_is_never_repeated() {
        let mut fixture = Fixture::new();
        fixture.remote.lose_tag.set(true);
        assert_eq!(fixture.run().result["stoppedAt"], TAG);
        let tag = fixture.remote.tag.replace(None);
        assert_eq!(fixture.run().result["stoppedAt"], TAG);
        fixture.remote.tag.replace(tag);
        fixture.remote.lose_install.set(true);
        assert_eq!(fixture.run().result["stoppedAt"], INSTALL);
        fixture.remote.installed.set(false);
        assert_eq!(fixture.run().result["stoppedAt"], INSTALL);
        assert_eq!(
            &*fixture.remote.effects.borrow(),
            &["create", "merge", "verify", "push", "install"]
        );
    }

    #[test]
    fn ci_and_target_drift_gate_the_irreversible_steps() {
        let mut fixture = Fixture::new();
        fixture.remote.source_drift.set(true);
        assert_eq!(fixture.run().result["stoppedAt"], PR);
        assert!(fixture.remote.effects.borrow().is_empty());
        fixture.remote.source_drift.set(false);
        fixture
            .remote
            .create_body
            .replace(Some("existing PR".into()));
        fixture.remote.conflicting_pull.set(true);
        assert_eq!(fixture.run().result["stoppedAt"], PR);
        assert!(fixture.remote.effects.borrow().is_empty());
        fixture.remote.conflicting_pull.set(false);
        fixture.remote.red.set(Some(20));
        assert_eq!(fixture.run().result["stoppedAt"], REVIEW);
        assert!(fixture.remote.effects.borrow().is_empty());
        fixture.remote.red.set(None);
        fixture.remote.parent_drift.set(true);
        assert_eq!(fixture.run().result["stoppedAt"], MERGE);
        assert_eq!(&*fixture.remote.effects.borrow(), &["merge"]);
    }

    #[test]
    fn remote_ci_success_needs_the_authoritative_receipt() {
        let mut fixture = Fixture::new();
        fixture.remote.ci_policy.set(true);
        fixture.remote.ci_pending.set(true);
        let result = fixture.run().result;
        assert_eq!(result["stoppedAt"], VERIFY);
        assert_eq!(result["neededEvidence"]["commit"], FINAL);
        assert_eq!(result["neededEvidence"]["ciEvidence"]["run"]["id"], 100);
        assert_eq!(&*fixture.remote.effects.borrow(), &["create", "merge"]);
        // Even an otherwise passing receipt must bind the exact remote evidence.
        fixture.remote.verified.set(true);
        assert_eq!(fixture.run().result["stoppedAt"], VERIFY);
        assert_eq!(&*fixture.remote.effects.borrow(), &["create", "merge"]);
    }

    #[test]
    fn pending_ci_resumes_with_the_original_intents_and_the_full_engine_receipt() {
        let mut fixture = Fixture::new();
        fixture.remote.ci_policy.set(true);
        fixture.remote.ci_pending.set(true);
        assert_eq!(fixture.run().result["stoppedAt"], VERIFY);
        let intents = |journal: &Journal| {
            [PR, MERGE, VERIFY].map(|step| journal.last("intent", step, 1).unwrap().clone())
        };
        let saved = intents(&fixture.journal);
        fixture.remote.ci_pending.set(false);
        fixture.remote.ci_attempt.set(2);
        fixture.remote.ci_receipt_attempt.set(Some(2));
        let done = fixture.run();
        assert_eq!(done.code, 0);
        assert_eq!(intents(&fixture.journal), saved);
        assert_eq!(
            &*fixture.remote.ci_verify_runs.borrow(),
            &["verify-child", "verify-child"]
        );
        assert_eq!(
            &*fixture.remote.effects.borrow(),
            &["create", "merge", "push", "install"]
        );
        let evidence = &done.result["receipts"][VERIFY];
        assert_eq!(evidence["remoteCi"]["attempt"], 2);
        assert_eq!(
            evidence["verification"]["ciEvidence"]["jobs"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn an_old_attempt_wrong_provider_or_different_commit_cannot_unlock_tagging() {
        let mut fixture = Fixture::new();
        fixture.remote.ci_policy.set(true);
        fixture.remote.ci_attempt.set(2);
        fixture.remote.ci_receipt_attempt.set(Some(1));
        assert_eq!(fixture.run().result["stoppedAt"], VERIFY);
        fixture.remote.ci_receipt_attempt.set(Some(2));
        fixture.remote.ci_receipt_repo.set(Some(72));
        assert_eq!(fixture.run().result["stoppedAt"], VERIFY);
        fixture.remote.ci_receipt_repo.set(None);
        fixture.remote.ci_receipt_commit.set(Some(HEAD));
        assert_eq!(fixture.run().result["stoppedAt"], VERIFY);
        assert_eq!(&*fixture.remote.effects.borrow(), &["create", "merge"]);
    }

    #[test]
    fn a_bad_digest_or_preexisting_tag_stops_progress() {
        let mut fixture = Fixture::new();
        fixture.remote.tag.replace(Some(Tag {
            object: ANNOTATION.into(),
            commit: BASE.into(),
        }));
        assert_eq!(fixture.run().result["stoppedAt"], PR);
        assert!(fixture.remote.effects.borrow().is_empty());
        fixture.remote.tag.replace(None);
        fixture.remote.wrong_digest.set(true);
        let result = fixture.run().result;
        assert_eq!(result["stoppedAt"], RELEASE);
        assert!(result["infra"]
            .as_str()
            .unwrap()
            .contains("SHA-256 mismatch"));
        assert_eq!(
            &*fixture.remote.effects.borrow(),
            &["create", "merge", "verify", "push"]
        );
    }

    #[test]
    fn actions_run_selection_binds_workflow_event_branch_head_and_latest_result() {
        let row = |id, number, head, result| {
            json!({
                "id": id, "workflow_id": 10, "run_number": number, "run_attempt": 2,
                "head_sha": head, "event": "push", "head_branch": "v1.2.3",
                "repository": { "id": 71, "full_name": "fixture/repo" },
                "head_repository": { "id": 71, "full_name": "fixture/repo" },
                "status": "completed", "conclusion": result
            })
        };
        let good = row(42, 2, FINAL, "success");
        let unrelated = row(43, 3, HEAD, "success");
        let evidence = |rows: Vec<Value>| {
            ci_evidence(
                &json!([{ "total_count": rows.len(), "workflow_runs": rows }]),
                "fixture/repo",
                10,
                FINAL,
                "push",
                "v1.2.3",
                None,
            )
        };
        assert_eq!(
            evidence(vec![good.clone(), unrelated]).unwrap()["runId"],
            42
        );
        assert!(evidence(vec![good.clone(), row(44, 3, FINAL, "failure")]).is_err());
        assert!(evidence(vec![good, row(45, 2, FINAL, "success")]).is_err());
    }

    #[test]
    fn named_pr_jobs_require_complete_pages_and_the_exact_linked_attempt() {
        let fixture = Fixture::new();
        fixture
            .remote
            .create_body
            .replace(Some("existing PR".into()));
        let pr = fixture.remote.pulls().unwrap().pop().unwrap();
        let run = json!({
            "id": 100, "workflow_id": 10, "run_number": 7, "run_attempt": 2,
            "head_sha": HEAD, "event": "pull_request", "head_branch": pr.source,
            "repository": { "id": 71, "full_name": "fixture/repo" },
            "head_repository": { "id": 71, "full_name": "fixture/repo" },
            "pull_requests": [{ "number": pr.number,
                "head": { "sha": HEAD, "ref": pr.source, "repo": { "id": 71 } },
                "base": { "ref": pr.main, "repo": { "id": 71 } }
            }],
            "status": "completed", "conclusion": "success"
        });
        let select = |current: &Value| {
            let mut older = run.clone();
            older["id"] = json!(99);
            older["run_number"] = json!(6);
            let pages = json!([
                { "total_count": 2, "workflow_runs": [older] },
                { "total_count": 2, "workflow_runs": [current] }
            ]);
            ci_evidence(
                &pages,
                "fixture/repo",
                10,
                HEAD,
                "pull_request",
                &pr.source,
                Some(&pr),
            )
        };
        let selected = select(&run).unwrap();
        assert_eq!(selected["runId"], 100);
        let mut merge_ref_run = run.clone();
        merge_ref_run["head_sha"] = json!(FINAL);
        assert_eq!(select(&merge_ref_run).unwrap()["runId"], 99);
        let mut unrelated_pr = run.clone();
        unrelated_pr["pull_requests"][0]["number"] = json!(11);
        assert_eq!(select(&unrelated_pr).unwrap()["runId"], 99);

        let job = |id, name| {
            json!({ "id": id, "name": name, "run_id": 100, "run_attempt": 2,
            "head_sha": HEAD, "status": "completed", "conclusion": "success" })
        };
        let names = BTreeSet::from([
            "test (windows-latest)".to_owned(),
            "test (macos-latest)".to_owned(),
            "test (ubuntu-latest)".to_owned(),
        ]);
        let mut pages = json!([
            { "total_count": 3, "jobs": [job(1, "test (windows-latest)")] },
            { "total_count": 3, "jobs": [job(2, "test (macos-latest)"), job(3, "test (ubuntu-latest)")] }
        ]);
        assert!(required_jobs(&pages, &selected, &names).is_ok());
        assert!(required_jobs(&json!([pages[0]]), &selected, &names).is_err());
        for (field, value) in [
            ("run_attempt", json!(1)),
            ("run_id", json!(99)),
            ("head_sha", json!(FINAL)),
            ("conclusion", json!("skipped")),
            ("name", json!("test (macos-latest)")),
        ] {
            let mut wrong = pages.clone();
            wrong[1]["jobs"][1][field] = value;
            assert!(required_jobs(&wrong, &selected, &names).is_err(), "{field}");
        }
        pages[1]["jobs"][1]["id"] = json!(2);
        assert!(required_jobs(&pages, &selected, &names).is_err());
    }
}
