use crate::{flow_world::FlowWorld, harness::World};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::UNIX_EPOCH,
};

type Observations = Vec<Value>;

const SEARCH: &str = "flow-workspace-audit-search";
const COPIES: &str = "flow-workspace-audit-copies";

pub fn flow_workspace_audit_search(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record(bin, out, scratch, SEARCH, search)
}

pub fn flow_workspace_audit_copies(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record(bin, out, scratch, COPIES, copies)
}

fn record(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    scenario: fn(&mut World, &FlowWorld, &Path, &mut Observations) -> io::Result<()>,
) -> io::Result<()> {
    let mut world = World::for_scenario(out, scratch, id)?;
    let mut observations = Observations::new();
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let result = FlowWorld::create(&mut world).and_then(|fixture| {
        observe(
            &world,
            &mut observations,
            "fixtureBase",
            json!(fixture.base),
        )?;
        scenario(&mut world, &fixture, &exe, &mut observations)
    });
    let verdict = if result.is_ok() { "pass" } else { "fail" };
    fs::write(
        out.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&json!({
            "scenario": id, "root": world.root, "commands": world.commands,
            "assertions": world.assertions, "observations": observations, "verdict": verdict,
        }))?,
    )?;
    result
}

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
    json: Value,
}

fn flow(w: &mut World, f: &FlowWorld, exe: &Path, argv: &[&str]) -> io::Result<Output> {
    let args: Vec<_> = std::iter::once("flow")
        .chain(argv.iter().copied())
        .map(str::to_owned)
        .collect();
    let (code, stdout, stderr) = w.command(exe, &args, &f.repo)?;
    let json = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    Ok(Output {
        code,
        stdout,
        stderr,
        json,
    })
}

fn assert(w: &mut World, name: &str, condition: bool) -> io::Result<()> {
    w.assertion(name.into(), condition)
}

fn observe(w: &World, o: &mut Observations, name: &str, value: Value) -> io::Result<()> {
    if o.iter().any(|entry| entry["name"] == name) {
        return Err(invalid(&format!("duplicate observation {name}")));
    }
    let fixture = w
        .dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("invalid observation fixture name"))?;
    o.push(json!({
        "fixture": fixture,
        "afterCommands": w.commands.len(),
        "name": name,
        "value": value,
    }));
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn string<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field].as_str().ok_or_else(|| invalid(field))
}

fn json_file(file: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(file)?)?)
}

fn input(w: &World, o: &mut Observations, name: &str, file: &Path, value: Value) -> io::Result<()> {
    fs::write(file, serde_json::to_vec(&value)?)?;
    observe(w, o, name, json!({"path": file, "bytes": fs::read(file)?}))
}

fn optional_metadata(file: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(file) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn optional_bytes(file: &Path) -> io::Result<Value> {
    match optional_metadata(file)? {
        Some(meta) if meta.is_file() && !linked(&meta) => Ok(json!(fs::read(file)?)),
        Some(_) => Err(invalid("unexpected fixture file type")),
        None => Ok(Value::Null),
    }
}

fn names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn flow_entries(dir: &Path) -> io::Result<Value> {
    match optional_metadata(dir)? {
        Some(meta) if meta.is_dir() && !linked(&meta) => Ok(json!(names(dir)?)),
        Some(_) => Err(invalid("unexpected flows directory type")),
        None => Ok(Value::Null),
    }
}

fn snapshot(dir: &Path, known: &[&str]) -> io::Result<Value> {
    match optional_metadata(dir)? {
        Some(meta) if meta.is_dir() && !linked(&meta) => {
            let mut rows = Vec::new();
            for name in names(dir)? {
                if !known.contains(&name.as_str()) {
                    return Err(invalid("unexpected fixture artifact"));
                }
                let bytes = optional_bytes(&dir.join(&name))?;
                if bytes.is_null() {
                    return Err(invalid("fixture artifact disappeared"));
                }
                rows.push(json!({"path": name, "bytes": bytes}));
            }
            Ok(json!(rows))
        }
        Some(_) => Err(invalid("unexpected fixture directory type")),
        None => Ok(Value::Null),
    }
}

fn archive_observation(w: &World, o: &mut Observations, name: &str, dir: &Path) -> io::Result<()> {
    observe(
        w,
        o,
        name,
        snapshot(dir, &[".zodchi-audit.json", "first.txt"])?,
    )
}

fn audit_dir(flows: &Path, result: &Value) -> io::Result<PathBuf> {
    let id = string(result, "runId")?;
    if id.len() != 22
        || !id.bytes().enumerate().all(|(index, b)| match index {
            8 | 15 => b == b'-',
            0..=14 => b.is_ascii_digit(),
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
    {
        return Err(invalid("invalid recorded audit run ID"));
    }
    let dir = flows.join(id);
    let meta = fs::symlink_metadata(flows)?;
    if !meta.is_dir()
        || linked(&meta)
        || result["journal"] != json!(dir)
        || result["inventory"] != json!(dir.join("inventory.json"))
    {
        return Err(invalid("audit artifacts are outside the expected run"));
    }
    Ok(dir)
}

fn journal(w: &World, o: &mut Observations, name: &str, dir: &Path) -> io::Result<()> {
    let files = snapshot(
        dir,
        &["events.jsonl", "inventory.json", "result.json", "run.json"],
    )?;
    observe(w, o, name, json!({"path": dir, "files": files}))
}

fn workspace_times(root: &Path, paths: &[&str]) -> io::Result<Value> {
    let mut times = Vec::new();
    for name in paths {
        let changed = fs::symlink_metadata(root.join(name))?.modified()?;
        let millis = changed
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_millis() as u64;
        times.push(json!([name, millis]));
    }
    Ok(json!(times))
}

fn journal_text(dir: &Path) -> io::Result<String> {
    let mut text = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if linked(&meta) {
            return Err(invalid("unexpected journal link"));
        }
        text.push(if meta.is_dir() {
            journal_text(&entry.path())?
        } else {
            String::from_utf8_lossy(&fs::read(entry.path())?).into_owned()
        });
    }
    Ok(text.join("\n"))
}

#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::symlink_file as symlink;

fn search(w: &mut World, f: &FlowWorld, exe: &Path, o: &mut Observations) -> io::Result<()> {
    let root = w.dir.join("workspace");
    let flows = w.zhome.join("flows");
    let term = "QuokkaPrivateFixture";
    let sigma = "ΟΣ";
    let lower = term.to_lowercase();
    let terms = w.dir.join("terms.txt");
    fs::create_dir_all(root.join("excluded/nested"))?;
    fs::write(&terms, format!("unused\n{term}\n{sigma}\n"))?;
    let matching_name = format!("match-{term}-{sigma}.txt");
    let matching_text = format!("{term} {lower}\nother\n{term}\n");
    fs::write(root.join(&matching_name), &matching_text)?;
    fs::write(root.join("excluded/nested/hidden.txt"), term)?;
    for dir in ["cache", "mycache"] {
        fs::create_dir(root.join(dir))?;
        fs::write(root.join(dir).join("item.txt"), sigma)?;
    }
    fs::write(
        root.join("binary.bin"),
        [b"\0".as_slice(), term.as_bytes()].concat(),
    )?;
    fs::write(
        root.join("large.txt"),
        format!("{term}{}", "x".repeat(1024 * 1024)),
    )?;
    let outside = w.dir.join("outside.txt");
    fs::write(&outside, term)?;
    let link = root.join("outside-link");
    symlink(&outside, &link)?;
    let args = w.dir.join("search.json");
    input(
        w,
        o,
        "searchInput",
        &args,
        json!({
            "root": root, "search": {"terms": terms, "exclude": ["excluded", "**/cache"], "maxFileMb": 1},
        }),
    )?;
    observe(w, o, "terms", json!(fs::read(&terms)?))?;
    observe(w, o, "beforeStart", flow_entries(&flows)?)?;
    observe(
        w,
        o,
        "workspaceTimes",
        workspace_times(
            &root,
            &[
                "binary.bin",
                "cache",
                "cache/item.txt",
                "excluded",
                "excluded/nested",
                "excluded/nested/hidden.txt",
                "large.txt",
                &matching_name,
                "mycache",
                "mycache/item.txt",
                "outside-link",
            ],
        )?,
    )?;
    observe(w, o, "outsideLink", json!(fs::read_link(&link)?))?;
    let result = flow(
        w,
        f,
        exe,
        &["workspace-audit", "--args", &args.to_string_lossy()],
    )?;
    assert(w, "search completes", result.code == 0)?;
    let dir = audit_dir(&flows, &result.json)?;
    journal(w, o, "surveyed", &dir)?;
    let inventory_path = dir.join("inventory.json");
    let inventory = json_file(&inventory_path)?;
    let files = inventory["search"]["files"]
        .as_array()
        .ok_or_else(|| invalid("search files"))?;
    let hits: Vec<_> = files
        .iter()
        .map(|file| json!([file["path"], file["terms"]]))
        .collect();
    assert(
        w,
        "only eligible text files match, with line numbers and term indices",
        json!(hits)
            == json!([
                ["match-[term 2]-[term 3].txt", [{"index": 2, "count": 3, "lines": [1, 3]}]],
                ["mycache/item.txt", [{"index": 3, "count": 1, "lines": [1]}]],
            ]),
    )?;
    // The digests pin the literal fixtures. Check the read-back bytes before using the content digest.
    assert(
        w,
        "the redacted path retains a fingerprint of the original",
        files[0]["pathSha256"]
            == "e516b23c61d84d240c1bf1196f924786e0788ffdf8dd52f7cd4849dda05646e0",
    )?;
    let content = fs::read(root.join(&matching_name))?;
    observe(w, o, "matchingBytes", json!(content))?;
    assert(
        w,
        "matching file size and digest identify the inspected bytes",
        content == matching_text.as_bytes()
            && files[0]["bytes"] == content.len()
            && files[0]["sha256"]
                == "644c032a512f6d650d61c43407870d2d3adce63630827413e94f2304de909d88",
    )?;
    let matching = inventory["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["path"] == files[0]["path"]));
    assert(
        w,
        "inventory and search describe the same bytes",
        matching.is_some_and(|item| {
            item["state"]["bytes"] == files[0]["bytes"]
                && item["state"]["sha256"] == files[0]["sha256"]
        }),
    )?;
    let summary = inventory["search"]["summary"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["index"] == 2));
    assert(
        w,
        "summary counts files and matches",
        summary == Some(&json!({"index": 2, "files": 1, "matches": 3})),
    )?;
    assert(
        w,
        "stdout contains no term",
        !result.stdout.to_lowercase().contains(&lower),
    )?;
    assert(
        w,
        "journal contains no term",
        !journal_text(&dir)?.to_lowercase().contains(&lower),
    )?;
    assert(
        w,
        "stdout and journal redact the term ending in uppercase sigma",
        !result.stdout.contains(sigma) && !journal_text(&dir)?.contains(sigma),
    )?;

    fs::remove_file(&inventory_path)?;
    fs::remove_file(dir.join("result.json"))?;
    fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(dir.join("events.jsonl"))?;
    journal(w, o, "beforeResume", &dir)?;
    let interrupted = flow(
        w,
        f,
        exe,
        &[
            "workspace-audit",
            "--resume",
            string(&result.json, "runId")?,
        ],
    )?;
    assert(
        w,
        "resuming an interrupted search requests a restart",
        interrupted.code != 0
            && (interrupted.stdout + &interrupted.stderr)
                .contains("Start a new workspace audit with the original arguments."),
    )?;
    assert(
        w,
        "resume writes no inventory without the original search",
        !inventory_path.exists(),
    )?;
    assert(
        w,
        "the interrupted run does not publish the private filename",
        !journal_text(&dir)?.contains(term),
    )?;
    journal(w, o, "interrupted", &dir)?;
    observe(w, o, "finalFlows", flow_entries(&flows)?)?;
    observe(
        w,
        o,
        "modelTurns",
        optional_bytes(&f.codex.join("fake-turns.jsonl"))?,
    )
}

fn nested_init(w: &World, o: &mut Observations, repo: &Path) -> io::Result<()> {
    let repo = repo.to_string_lossy();
    let args = ["-C", repo.as_ref(), "init", "--quiet"];
    let cwd = &w.root;
    let output = Command::new("git").args(args).current_dir(cwd).output()?;
    let code = output.status.code();
    observe(
        w,
        o,
        "nestedGitInit",
        json!({
            "program": "git", "argv": args, "cwd": cwd, "code": code, "timedOut": false,
            "stdoutBytes": output.stdout, "stderrBytes": output.stderr,
        }),
    )?;
    if code == Some(-1073741502) {
        return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
    }
    Ok(())
}

fn copies(w: &mut World, f: &FlowWorld, exe: &Path, o: &mut Observations) -> io::Result<()> {
    let root = w.dir.join("workspace");
    let archive = w.dir.join("verified copy");
    let flows = w.zhome.join("flows");
    fs::create_dir(&root)?;
    let nested = root.join("source repo");
    fs::create_dir_all(nested.join("worktree-dir"))?;
    nested_init(w, o, &nested)?;
    fs::write(
        nested.join("worktree-dir/working.txt"),
        "nested working file",
    )?;
    fs::write(root.join("first.txt"), "original file")?;
    fs::write(root.join("second.txt"), "changes before copying")?;
    let args = w.dir.join("audit.json");
    let reply = w.dir.join("reply.json");
    let args_name = args.to_string_lossy();
    let reply_name = reply.to_string_lossy();
    let term = "QuokkaArchiveÉchantillon";
    let lower = term.to_lowercase();
    let terms = w.dir.join("terms.txt");
    fs::write(&terms, format!("\u{feff}\n  {term}  \n"))?;
    let private_archive = w.dir.join(format!("copy-for-{lower}"));
    observe(w, o, "terms", json!(fs::read(&terms)?))?;
    observe(
        w,
        o,
        "workspaceTimes",
        workspace_times(&root, &["first.txt", "second.txt", "source repo"])?,
    )?;
    observe(w, o, "beforeStart", flow_entries(&flows)?)?;
    input(
        w,
        o,
        "refusedInput",
        &args,
        json!({"root": root, "archive": private_archive, "search": {"terms": terms}}),
    )?;
    let refused = flow(w, f, exe, &["workspace-audit", "--args", &args_name])?;
    assert(w, "the refusal identifies the private term by its original line index",
        refused.code == 2 && refused.json["refused"] == "The archive destination contains a private term at index 2. Choose a destination without it.")?;
    assert(
        w,
        "the refusal output contains no private term",
        !(refused.stdout + &refused.stderr)
            .to_lowercase()
            .contains(&lower),
    )?;
    let refused_flows = flow_entries(&flows)?;
    assert(
        w,
        "the refusal creates no audit journal",
        refused_flows.is_null() || refused_flows == json!([]),
    )?;
    observe(w, o, "refusedFlows", refused_flows)?;
    archive_observation(w, o, "refusedArchive", &private_archive)?;

    input(
        w,
        o,
        "cleanInput",
        &args,
        json!({"root": root, "archive": archive, "search": {"terms": terms}}),
    )?;
    let clean = flow(w, f, exe, &["workspace-audit", "--args", &args_name])?;
    assert(
        w,
        "search with a clean destination reaches the owner gate",
        clean.code == 2 && clean.json["status"] == "waiting",
    )?;
    let clean_dir = audit_dir(&flows, &clean.json)?;
    journal(w, o, "clean", &clean_dir)?;
    let clean_inventory = json_file(&clean_dir.join("inventory.json"))?;
    assert(
        w,
        "the clean start publishes the search inventory before copying",
        clean_inventory.get("search").is_some() && !archive.exists(),
    )?;
    archive_observation(w, o, "cleanArchive", &archive)?;

    input(
        w,
        o,
        "openedInput",
        &args,
        json!({"root": root, "archive": archive}),
    )?;
    let opened = flow(w, f, exe, &["workspace-audit", "--args", &args_name])?;
    assert(
        w,
        "the workflow hands the inventory to the owner",
        opened.code == 2 && opened.json["status"] == "waiting",
    )?;
    let dir = audit_dir(&flows, &opened.json)?;
    if dir == clean_dir {
        return Err(invalid(
            "the inventory-only start reused the search journal",
        ));
    }
    let id = string(&opened.json, "runId")?;
    let status = flow(w, f, exe, &["status", id])?;
    assert(
        w,
        "the next process sees the owner gate",
        status.json["status"] == "waiting" && status.json["step"] == "owner decisions",
    )?;
    journal(w, o, "opened", &dir)?;
    let inventory = json_file(&dir.join("inventory.json"))?;
    let repo = inventory["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["path"] == "source repo"));
    assert(
        w,
        "a repository is reported and cannot be picked",
        repo.is_some_and(|repo| repo["archivable"] == false),
    )?;
    assert(
        w,
        "inventory reports the nested repository",
        repo.is_some_and(|repo| repo["state"]["kind"] == "git"),
    )?;
    assert(
        w,
        "an inventory-only run with a nested worktree reports no search work",
        inventory.get("search").is_none(),
    )?;
    assert(w, "survey creates no archive", !archive.exists())?;
    archive_observation(w, o, "openedArchive", &archive)?;
    input(
        w,
        o,
        "staleReply",
        &reply,
        json!({"inventorySha256": "a different inventory", "copy": ["first.txt"]}),
    )?;
    let accepted = flow(w, f, exe, &["reply", id, "--file", &reply_name])?;
    assert(
        w,
        "the reply is stored for validation by the resumed workflow",
        accepted.code == 0,
    )?;
    let mismatch = flow(w, f, exe, &["workspace-audit", "--resume", id])?;
    assert(
        w,
        "a stale approval cannot authorize copies",
        mismatch.code == 2 && mismatch.json["status"] == "waiting",
    )?;
    assert(w, "no archive from a stale approval", !archive.exists())?;
    archive_observation(w, o, "staleArchive", &archive)?;
    journal(w, o, "stale", &dir)?;

    fs::write(root.join("second.txt"), "new source bytes")?;
    input(
        w,
        o,
        "approvedReply",
        &reply,
        json!({
            "inventorySha256": opened.json["inventorySha256"], "copy": ["first.txt", "second.txt"],
        }),
    )?;
    let accepted = flow(w, f, exe, &["reply", id, "--file", &reply_name])?;
    assert(w, "record the exact approved selection", accepted.code == 0)?;
    let copied = flow(w, f, exe, &["workspace-audit", "--resume", id])?;
    assert(
        w,
        "a changed source is reported and skipped",
        copied.code == 2 && copied.json["outcome"] == "partial",
    )?;
    let receipts = copied.json["copies"]
        .as_array()
        .ok_or_else(|| invalid("copy receipts"))?;
    let statuses: Vec<_> = receipts.iter().map(|row| &row["status"]).collect();
    assert(
        w,
        "the receipts reflect each actual action",
        json!(statuses) == json!(["verified", "skipped"]),
    )?;
    archive_observation(w, o, "copiedArchive", &archive)?;
    let first = fs::read(archive.join("first.txt"))?;
    assert(
        w,
        "the archived bytes match the inventory",
        first.as_slice() == b"original file"
            && receipts[0]["sha256"]
                == "8ddcc1a239d89c60513581ba66c0aeae1653ab43a609436b0966964fe2abeee3",
    )?;
    assert(
        w,
        "the approval preserves the original",
        root.join("first.txt").exists() && !archive.join("second.txt").exists(),
    )?;
    journal(w, o, "copied", &audit_dir(&flows, &copied.json)?)?;
    let retained: Vec<_> = [
        "first.txt",
        "second.txt",
        "source repo/worktree-dir/working.txt",
    ]
    .into_iter()
    .map(|name| fs::read(root.join(name)).map(|bytes| json!([name, bytes])))
    .collect::<io::Result<_>>()?;
    observe(w, o, "retained", json!(retained))?;
    let replay = flow(w, f, exe, &["workspace-audit", "--resume", id])?;
    assert(
        w,
        "resume returns the original receipt",
        replay.code == 2 && replay.json["copies"] == copied.json["copies"],
    )?;
    archive_observation(w, o, "replayArchive", &archive)?;
    journal(w, o, "replay", &audit_dir(&flows, &replay.json)?)?;
    observe(w, o, "finalFlows", flow_entries(&flows)?)?;
    observe(
        w,
        o,
        "modelTurns",
        optional_bytes(&f.codex.join("fake-turns.jsonl"))?,
    )
}
