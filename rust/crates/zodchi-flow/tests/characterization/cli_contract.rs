use super::*;

pub(super) fn controls(w: &World) {
    let id = "20260101-000000-abcdef";
    let missing = "20260101-000000-012345";
    let note = w.put("note.txt", "Keep the existing wording.\n");
    let note = note.to_str().unwrap();
    let scope = w.write("scope.json", &json!(["src/extra.mjs"]));
    let scope = scope.to_str().unwrap();
    w.write(
        &format!("zodchi/flows/{id}/run.json"),
        &json!({
            "runId":id, "workflow":"code-package", "version":"1", "release":"1.0.3", "repo":w.repo,
            "inputs":{"args":{"budget":{"calls":1}}}
        }),
    );
    w.put(&format!("zodchi/flows/{id}/events.jsonl"), "");
    // The CLI also appends events, so load the current history for each fixture write.
    let append = |event: Value| {
        let (mut journal, _) = Journal::open(&w.home, id).unwrap();
        let _lock = journal.lock().unwrap();
        journal.load().unwrap();
        journal.append(event).unwrap();
    };
    append(json!({"kind":"waiting","step":"write","reason":"budget"}));
    let status = w.flow(&["status", id]);
    assert_eq!(status.code(0).result["status"], "waiting");
    let handoff = w.flow(&["status", id, "--handoff"]);
    assert_eq!(handoff.code(0).result["step"], "write");
    let remark = w.flow(&["remark", id, "--file", note]);
    assert_eq!(remark.code(0).result["status"], "recorded");
    let saved_remark = format!(
        "remarks/{}.json",
        remark.result["remarkId"].as_str().unwrap()
    );
    assert_eq!(
        read_json(&w.run(id).join(&saved_remark))["text"],
        "Keep the existing wording."
    );
    let extend = w.flow(&["budget", id, "--add-calls", "2"]);
    assert_eq!(extend.code(0).result["budget"]["callLimit"], 3);
    assert_eq!(w.flow(&["apply", id]).code(2).result["status"], "blocked");
    append(json!({"kind":"waiting","step":"apply write","scope":["src/extra.mjs"]}));
    let allowed = w.flow(&["reply", id, "--allow-files", scope]);
    assert_eq!(
        allowed.code(0).result["allowFiles"],
        json!(["src/extra.mjs"])
    );
    append(json!({"kind":"waiting","step":"write","question":"Accept these words?"}));
    let reply = w.flow(&["reply", id, "--file", note]);
    assert_eq!(reply.code(0).result["status"], "ready");
    let (j, _) = Journal::open(&w.home, id).unwrap();
    assert_eq!(
        jsonl(&j.file("events.jsonl")).last().unwrap()["ownerAnswer"],
        "Keep the existing wording."
    );
    j.write_value(
        "worker-result.json",
        &json!({"status": "stopped", "stoppedAt": "verify full", "next": "old stop",
            "fullVerification": {"status": "failed", "tree": "old-tree"}}),
    )
    .unwrap();
    assert_eq!(w.flow(&["status", id]).code(0).result["status"], "ready");
    let snapshot = w.flow(&["status", id, "--short", "--json"]);
    let run = &snapshot.code(0).result["run"];
    assert_eq!(run["state"], "ready");
    assert_eq!(run["stage"], "writer");
    assert!(run.get("stop").is_none());
    let short = w.flow_text(&["status", id, "--short"]);
    let text = &short.code(0).out;
    assert!(text.contains("ready  writer"), "{text}");
    assert!(
        !text.contains("old stop") && !text.contains("Keep the existing wording."),
        "{text}"
    );
    let handoff = w.flow_text(&["status", id, "--handoff", "--text"]);
    let text = &handoff.code(0).out;
    assert!(text.contains("ready  writer"), "{text}");
    assert!(
        !text.contains("old-tree") && !text.contains("stoppedAt:"),
        "{text}"
    );
    let watch = w.flow(&["wait", id, "--on", "stage", "--timeout-min", "0", "--json"]);
    assert_eq!(watch.code(3).result["events"], json!([]));
    w.flow(&["_worker", missing]).wrong("No run");
    w.flow(&["_worker", missing, "write"]).wrong("No run");
}

#[test]
pub(super) fn workflow_help_matches_observed_stage_labels() {
    let w = World::new();
    for (workflow, recorded_steps) in [
        (
            "code-package",
            &["write", "checks 1", "review 1", "close 1"][..],
        ),
        ("branch-review", &["verify", "architecture", "review"][..]),
        ("research", &["constraints", "ask q2", "check f1"][..]),
        ("design-brief", &["facts 2", "draft", "review"][..]),
        ("ops-script", &["snapshot 1", "static 1", "dry 1.2"][..]),
    ] {
        let help = w.flow(&[workflow, "--help"]);
        let stages = &help.code(0).result["stages"];
        let id = new_run_id();
        let mut journal =
            Journal::create(&w.home, &id, &json!({"runId": id, "workflow": workflow})).unwrap();
        for step in recorded_steps {
            journal
                .append(json!({"kind": "intent", "step": step}))
                .unwrap();
        }
        let observed = w.flow(&[
            "wait",
            &id,
            "--on",
            "stage",
            "--after",
            "start",
            "--timeout-min",
            "0",
            "--json",
        ]);
        let events = observed.code(0).result["events"].as_array().unwrap();
        let labels: Vec<_> = events.iter().map(|event| &event["stage"]).collect();
        if workflow == "ops-script" {
            assert_eq!(stages["coverage"], "generic");
            assert!(stages.get("labels").is_none());
            assert_eq!(json!(labels), json!(["snapshot", "static", "dry"]));
            assert!(events
                .iter()
                .all(|event| event["stageCoverage"] == stages["coverage"]));
            assert_eq!(events[2]["round"], 1);
            assert_eq!(events[2]["attempt"], 2);
        } else {
            assert_eq!(stages["coverage"], "declared");
            assert_eq!(json!(labels), stages["labels"], "{workflow}");
            assert!(events
                .iter()
                .all(|event| event.get("stageCoverage").is_none()));
        }
        let replay = w.flow_text(&[
            "wait",
            &id,
            "--on",
            "stage",
            "--after",
            "start",
            "--timeout-min",
            "0",
        ]);
        // Each printed block opens with the printed-at stamp ("at HH:MM local … · HH:MM UTC").
        let out = &replay.code(0).out;
        let mut lines = out.lines().filter(|line| !line.starts_with("at "));
        for event in events {
            let seq = event["seq"].as_u64().unwrap();
            let stage = event["stage"].as_str().unwrap();
            let line = lines.next().unwrap();
            assert!(
                line.starts_with(&format!("{id}  {workflow}  running  ")),
                "{line}"
            );
            assert!(
                line.contains(stage) && line.ends_with(&format!("#{seq}")),
                "{line}"
            );
        }
        let cursor = observed.result["cursor"].as_str().unwrap();
        let cursor_line = format!("cursor: {cursor}");
        assert_eq!(lines.next(), Some(cursor_line.as_str()));
        assert_eq!(lines.next(), None);

        let continued = w.flow(&[
            "wait",
            &id,
            "--on",
            "stage",
            "--after",
            cursor,
            "--timeout-min",
            "0",
            "--json",
        ]);
        assert_eq!(
            continued.code(3).result,
            json!({
                "schemaVersion": 1, "status": "timeout", "events": [], "cursor": cursor,
            })
        );
    }
}

#[test]
pub(super) fn workspace_audit_help_archive_reply_matches_dispatch() {
    let w = World::new();
    let help = w.flow(&["workspace-audit", "--help"]);
    let entry = &help.code(0).result;
    assert_eq!(
        entry["answerForms"][0]["command"],
        "zodchi flow reply <id> --file <decision.json>"
    );
    assert_eq!(
        entry["commands"]["resume"],
        "zodchi flow workspace-audit --resume <id>"
    );
    w.put("workspace/note.txt", "Keep this note.");
    let args = w.write(
        "audit.json",
        &json!({"root": w.dir.join("workspace"), "archive": w.dir.join("archive")}),
    );
    let args = args.to_str().unwrap();
    let started = w.flow(&["workspace-audit", "--args", args]);
    let waiting = &started.code(2).result;
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let answer = w.write(
        "decision.json",
        &json!({"inventorySha256": waiting["inventorySha256"], "copy": ["note.txt"]}),
    );
    w.flow(&["reply", id, "--file", answer.to_str().unwrap()])
        .code(0);
    let resumed = w.flow(&["workspace-audit", "--resume", id]);
    assert_eq!(resumed.code(0).result["approved"], true);
    assert_eq!(
        fs::read_to_string(w.dir.join("archive/note.txt")).unwrap(),
        "Keep this note."
    );
}

#[test]
pub(super) fn cli_catalog_controls_and_invalid_calls() {
    let w = World::new();
    let list = w.flow(&["list"]);
    let list = &list.code(0).result;
    let help = w.flow(&["--help"]);
    let help = &help.code(0).result;
    assert_eq!(help["catalog"], *list);
    let recorded = baseline();
    let usage = recorded["usage"].as_str().unwrap()
        .replacen(
            "zodchi flow <workflow> --args <file.json> [--detach]\n",
            concat!(
                "zodchi flow <workflow> --args <file.json> [--detach] [--level <name>]\n",
                "       zodchi flow code-package --args <file.json> --detach [--notify-origin]\n",
                "       zodchi flow code-package --resume <run-id> --detach [--notify-origin]\n",
            ),
            1,
        )
        .replace("       zodchi flow <workflow> --resume", concat!(
            "       zodchi flow branch-review --args <file.json> --dry-run\n",
            "       zodchi flow repo-audit --args <file.json> --dry-run\n",
            "       zodchi flow release-sequence --args <file.json> --dry-run\n",
            "       zodchi flow verify <commit-or-ref> [--repo <dir>] [--args <file.json>] [--only checks|verify] [--detach]\n",
            "       zodchi flow verify <commit-or-ref> --release [--repo <dir>] [--detach]\n",
            "       zodchi flow <workflow> --resume",
        ))
        .replace(
            "--allow-files <file.json>\n",
            concat!(
                "--allow-files <file.json> [--file <text>]\n",
                "       zodchi flow reply <run-id> --file <text> [--context <path> ...]\n",
            ),
        )
        .replace(
            "\nPrints the result JSON.",
            concat!(
                "\nFor a code-package review-gap reply, --context requires ",
                "an 'attach context or verification' decision in the answer file.\n",
                "Prints the result JSON.",
            ),
        )
        .replace(
            "zodchi flow <workflow> --resume <run-id> [--args <file.json>] [--rerun <step>] [--detach]",
            "zodchi flow <workflow> --resume <run-id> [--args <file.json>] [--resume-approval <file.json>] [--rerun <step>] [--detach]",
        )
        .replace("0 success or approved,", "0 success, approved or closed by the owner,")
        // 1.0.8: the attention list and the integration ref commands.
        .replace("       zodchi flow runs [--active]
", "       zodchi flow runs [--active]
       zodchi flow attention [--json]
")
        .replace("       zodchi flow apply <run-id>
", concat!(
            "       zodchi flow apply <run-id>
",
            "       zodchi flow integrate <run-id> --onto <ref> [--from <commit>] [--check <command> ...]
",
            "       zodchi flow integrate --status <ref>
",
            "       zodchi flow integrate --enqueue <run-id> --onto refs/heads/<branch>\n",
            "       zodchi flow integrate --queue-status refs/heads/<branch>\n",
            "       zodchi flow integrate --drain refs/heads/<branch>\n",
            "       zodchi flow integrate --skip <run-id> --onto refs/heads/<branch> --reason <text>\n",
            "       zodchi flow integrate --replace <run-id> --with <approved-run-id> --onto refs/heads/<branch> --reason <text>\n",
            "       zodchi flow integrate --withdraw <run-id> --onto refs/heads/<branch> --reason <text>\n",
            "       zodchi flow land <ref> [--expect <commit>]
",
            "       zodchi flow land <queue-ref> --onto refs/heads/<branch> --tip <commit>\n",
            // 1.0.8: the wave plan check and its reconciler.
            "       zodchi flow wave validate <plan>
",
            "       zodchi flow wave run <plan> [--detach]
",
            "       zodchi flow wave resume <wave-id> [--detach]
",
            "       zodchi flow wave status <wave-id> [--json]
",
            "       zodchi flow wave wait <wave-id> [--timeout-min N]
",
            // 1.0.8 W3: owner decisions on one node and landing a finished wave.
            "       zodchi flow wave retry <wave-id> <node> --reason <text>
",
            "       zodchi flow wave retry <wave-id> --final\n",
            "       zodchi flow wave amend <wave-id> --args <file.json>\n",
            "       zodchi flow wave amend <wave-id> --args <file.json> --expert\n",
            "       zodchi flow wave accept <wave-id> --reason <text>\n",
            "       zodchi flow wave skip <wave-id> <node> --reason <text>
",
            "       zodchi flow wave land <wave-id>
",
        ));
    assert_eq!(help["usage"], usage.as_str());
    let mut prior_catalog = list.clone();
    let prior_entries = prior_catalog["workflows"].as_array_mut().unwrap();
    for entry in prior_entries.iter_mut() {
        if entry.get("commands").is_some() {
            let entry = entry.as_object_mut().unwrap();
            for field in [
                "useWhen",
                "avoidWhen",
                "inputs",
                "rules",
                "refusals",
                "answerForms",
                "commands",
                "result",
                "briefTemplate",
                "positionals",
                "flags",
                "stages",
            ] {
                entry.remove(field);
            }
        }
    }
    let verify = prior_entries
        .iter()
        .position(|entry| entry["name"] == "verify")
        .unwrap();
    let audit = prior_entries
        .iter()
        .position(|entry| entry["name"] == "repo-audit")
        .unwrap();
    assert_eq!(
        prior_entries[audit]["required"],
        json!(["left", "right", "questions"])
    );
    assert_eq!(prior_entries[audit]["docs"], "docs/repo-audit.md");
    assert_eq!(
        prior_entries.remove(verify),
        json!({
            "name": "verify",
            "version": "1",
            "domain": "core",
            "purpose": "Run the project's verification on a committed tree without a model call.",
            "limits": "Runs the committed plan in the shared check checkout and records a reusable receipt.",
            "required": ["commit-or-ref"],
            "docs": "docs/flow.md#verify-a-commit",
            "example": { "commit-or-ref": "HEAD" }
        })
    );
    let release = prior_entries
        .iter()
        .find(|entry| entry["name"] == "release-sequence")
        .unwrap();
    assert_eq!(release["required"], json!(["repo", "releasePlan"]));
    assert_eq!(release["docs"], "docs/release-sequence.md");
    prior_entries
        .retain(|entry| entry["name"] != "repo-audit" && entry["name"] != "release-sequence");
    let package = prior_entries
        .iter_mut()
        .find(|entry| entry["name"] == "code-package")
        .unwrap();
    let limits = package["limits"]
        .as_str()
        .unwrap()
        .strip_suffix(" Set kind to analysis to select hardWriter (the default is code).")
        .unwrap();
    package["limits"] = json!(limits);
    assert_eq!(
        sha256_hex(prior_catalog.to_string()),
        recorded["catalogSha256"].as_str().unwrap()
    );
    let names: BTreeSet<_> = list["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    let captured: BTreeSet<_> = recorded["runs"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .chain(["verify", "repo-audit", "release-sequence"])
        .collect();
    assert_eq!(names, captured);
    assert_eq!(w.flow(&["-h"]).code(0).result, *help);
    let entries = list["workflows"].as_array().unwrap();
    for entry in entries {
        let name = entry["name"].as_str().unwrap();
        assert_eq!(w.flow(&[name, "--help"]).code(0).result, *entry);
        if name == "code-package" {
            assert_eq!(
                entry["dryRun"],
                "zodchi flow code-package --args <file.json> --dry-run"
            );
        }
    }
    let repo = w.repo.to_str().unwrap();
    assert_eq!(w.flow(&["list", "--repo", repo]).code(0).result, *list);
    let review_gap_reply = [
        "zodchi",
        "flow",
        "reply",
        "<run-id>",
        "--file",
        "<answer-file>",
        "--context",
        "<path>",
    ];
    let review_gap_policy = concat!(
        "For a review-gap reply, repeat --context for each exact path ",
        "in the checked candidate. Record the reply, then resume with the same ID.",
    );
    let guide = w.flow(&["guide", "--repo", repo, "--json"]);
    let recover = &guide.code(0).result["recover"];
    assert_eq!(recover["reviewGapReply"], json!(review_gap_reply));
    assert!(recover["policy"]
        .as_str()
        .unwrap()
        .contains(review_gap_policy));
    let guide = w.flow_text(&["guide", "--repo", repo]);
    let text = &guide.code(0).out;
    let review_gap_command = format!("  {}", review_gap_reply.join(" "));
    assert!(text.lines().any(|line| line == review_gap_command.as_str()));
    assert!(text.contains(review_gap_policy));
    w.write(
        "repo/.zodchi/workflows.json",
        &json!({"domains": ["video"]}),
    );
    w.git(&["add", ".zodchi/workflows.json"]);
    w.git(&["commit", "-qm", "Enable the video domain"]);
    w.write("repo/.zodchi/workflows.json", &json!({"domains": []}));
    let mut expected = list.clone();
    expected["workflows"]
        .as_array_mut()
        .unwrap()
        .retain(|row| row["domain"] == "core" || row["domain"] == "video");
    assert_ne!(expected, *list);
    assert_eq!(w.flow(&["list", "--repo", repo]).code(0).result, expected);
    w.flow(&["verify", "HEAD", "--repo", repo, "--only", "other"])
        .wrong("--only accepts checks or verify.");
    let overrides = w.write("verify-overrides.json", &json!({"commit-or-ref": "HEAD"}));
    w.flow(&[
        "verify",
        "HEAD",
        "--repo",
        repo,
        "--args",
        overrides.to_str().unwrap(),
    ])
    .wrong("Unknown verification argument: commit-or-ref");
    let cleanup = w.flow(&["cleanup", "--help"]);
    assert!(cleanup.code(0).result["usage"]
        .as_str()
        .unwrap()
        .starts_with("Usage: zodchi flow cleanup"));
    let cleanup = w.flow(&["cleanup"]);
    assert_eq!(cleanup.code(0).result["apply"], false);
    for (args, message) in [
        (&[][..], "Usage: zodchi flow"),
        (&["runs", "--args", "x"][..], "Usage: zodchi flow"),
        (&["list", "--bad"][..], "No workflow"),
        (
            &["unknown-workflow"][..],
            "No workflow \"unknown-workflow\"",
        ),
        (
            &["unknown-workflow", "--help"][..],
            "No workflow \"unknown-workflow\"",
        ),
        (&["status"][..], "No workflow"),
        (&["cleanup", "--bad"][..], "Usage: zodchi flow cleanup"),
        (
            &["code-package", "--args"][..],
            "Unexpected argument: --args",
        ),
        (
            &["research", "--detach", "--detach"][..],
            "Unexpected argument: --detach",
        ),
        (
            &["video", "--args", "nowhere.json"][..],
            "Cannot read the args",
        ),
        (&["status", "/invalid"][..], "Not a run id"),
    ] {
        let call = w.flow(args);
        call.wrong(message);
        let prefix = match args {
            [] | ["runs", "--args", "x"] => Some(String::new()),
            ["list", "--bad"] | ["unknown-workflow"] | ["status"] => Some(format!(
                "No workflow {:?} in zodchi flow. Run zodchi flow list for the catalog.\n",
                args[0]
            )),
            ["code-package", "--args"] | ["research", "--detach", "--detach"] => {
                Some(format!("Unexpected argument: {}\n", args[1]))
            }
            _ => None,
        };
        if let Some(prefix) = prefix {
            assert_eq!(call.err.trim_end(), format!("{prefix}{usage}"));
        }
    }
    let invalid = w.put("invalid.json", "not json");
    w.flow(&["research", "--args", invalid.to_str().unwrap()])
        .wrong("are not JSON");
    let empty = w.write("empty.json", &json!({}));
    let empty = empty.to_str().unwrap();
    w.flow(&["research", "--args", empty, "--rerun", "ask q1"])
        .wrong("--rerun goes with --resume");
    let voice = w.flow(&["voiceover", "voices"]);
    assert_eq!(voice.code(0).result["voices"].as_array().unwrap().len(), 10);
    let voice_args = w.write("voice.json", &voiceover(&w));
    let voice_plan = w.flow(&["voiceover", "plan", "--args", voice_args.to_str().unwrap()]);
    assert_eq!(voice_plan.code(0).result["voice"], "marin");
    w.flow(&["youtube-publish", "connect", "--args", empty])
        .wrong("profile");
    w.flow(&["youtube-publish", "whoami", "--profile", "/invalid"])
        .wrong("profile");
    w.flow(&["video", "research", "--args", empty])
        .wrong("args.dir");
    for subcommand in ["publish", "stats"] {
        w.flow(&["video", subcommand, "/invalid", "--file", empty])
            .wrong("Not a run id");
    }
    controls(&w);
}
