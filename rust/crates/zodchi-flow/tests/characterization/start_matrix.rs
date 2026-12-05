use super::*;

pub(super) fn voiceover(w: &World) -> Value {
    json!({"dir":w.repo,"language":"en-US","paid":true,"cues":[{"startMs":0,"endMs":2000,"text":"A shelf."}]})
}

pub(super) fn video_args(w: &World, adopt: bool) -> Value {
    let tool = w.tool(
        &checkout().join("scripts/e2e/fixtures/video-tool.rs"),
        "video-tool",
    );
    let source = w.put("media/source.mp4", "fixture MP4");
    w.put("frame.png", png());
    w.put("media/brief.md", "Show how the field is filled.\n");
    w.put("media/scenario.md", "Show one field.\n");
    let edit = json!({
        "proposed":{"title":"An opening","description":"","prompt":"Make a short.","voiceText":""},
        "sources":[{"id":"screen","kind":"screen","path":source,"sha256":null,"note":""}],
        "segments":[{"id":"take","source":"screen","in":0.0,"out":1.0,"speed":1.0,"speedMarked":false,
            "reason":"Show the result.","evidence":"A saved receipt.","model":"","effort":""}],
        "audio":[],"costs":[],"claims":[]
    });
    let mut args = json!({"dir":w.dir.join("media"),"id":"short","format":"short","title":"An opening",
        "ffmpeg":tool, "ffprobe":tool});
    if adopt {
        args["adopt"] = json!({"file":source,"edit":edit});
    } else {
        let render = json!({"program":tool,"args":["render","{out}"]});
        args["brief"] = json!("brief.md");
        args["variants"] = json!([{"id":"one","scenario":"scenario.md","edit":edit,"probe":render,"final":render}]);
    }
    args
}

pub(super) fn youtube_args(w: &World) -> Value {
    let video = w.start("video", &video_args(w, true), None);
    video.code(2);
    let id = video.result["runId"]
        .as_str()
        .unwrap_or_else(|| panic!("{video:?}"));
    let artifact = &video.result["video"]["decision"]["artifact"];
    let answer = w.write(
        "video-owner.json",
        &json!({"decision":"accept","render":artifact["render"],
        "sha256":artifact["sha256"],"ownerWords":"Use this cut."}),
    );
    w.flow(&["reply", id, "--file", answer.to_str().unwrap()])
        .code(0);
    assert_eq!(
        w.flow(&["video", "--resume", id]).code(0).result["verdict"],
        "approved"
    );
    json!({"videoRun":id,"profile":"fixture","channelId":"UC0000000000000000000000",
        "title":"Private fixture","description":"One field.","categoryId":"22","selfDeclaredMadeForKids":false})
}

pub(super) fn start_fixture(w: &World, name: &str) -> Reply {
    let (args, cut) = match name {
        "code-package" => (package(w), Some("submit write")),
        "asset-round" => (asset_args(w), Some("asset ledger")),
        "branch-review" => {
            let base = w.git(&["rev-parse", "HEAD"]);
            w.put("repo/src/math.mjs", FIXED);
            w.git(&["commit", "-qam", "Implement clamp"]);
            w.answer("review", review());
            (
                json!({"repo":w.repo,"base":base,"label":"fixture","author":["codex/fake-writer"]}),
                Some("submit review"),
            )
        }
        "design-brief" => {
            let file = "repo1/src/math.mjs";
            let question = "How does clamp behave?";
            w.answer(
                "plan",
                json!({"questions":[{"question":question,"files":[file]}]}),
            );
            w.answer("facts 1", json!({"facts":[{"claim":"Returns its input.","file":file,"line":1,"quote":STUB.trim_end()}],"unknowns":[]}));
            w.answer("draft", json!({"markdown":"# Clamp\n\n## Goal\nKeep the value bounded.\n\n## Review boundary\nImportant: respect both limits.\nOut of scope: module changes.\n\n## Checks\nRead src/math.mjs.\n", "ownerDecisions":[],"unverified":[]}));
            w.answer("review", review());
            (
                json!({"label":"clamp","goal":"Keep the value bounded.","repos":[w.repo],"out":w.dir.join("draft.md"),
                "questions":[{"question":question,"files":["src/math.mjs"]}]}),
                Some("submit facts 1"),
            )
        }
        "incident-triage" => {
            let product = checkout().join("scripts/e2e/fixtures/incident-triage/product.mjs");
            w.put("data/status.txt", "ready\n");
            let adapter = w.write("adapter.json", &json!({"adapterVersion":1,"product":"Catalog","owner":"owner",
                "operations":{"status":{"description":"read status","argv":[node_path(w),product,"status"]}}}));
            (
                json!({"repo":w.repo,"incident":"fixture","adapter":adapter,"tmp":w.dir.join("incident"),"report":"Waiting for status."}),
                Some("incident lock published"),
            )
        }
        "method-question" => {
            w.answer("real 1", json!({"answer":"Two supports carry the shelf.","findings":[
                {"claim":"Two supports carry the shelf.","source":"https://example.test/shelf","quote":"Two supports carry the shelf."}],"notFound":[]}));
            (
                json!({"repo":w.repo,"tmp":w.dir.join("method"),"label":"shelf","context":"A workshop shelf.",
                "realLife":["How is the shelf supported?"],"games":["How do games reuse the shelf?"]}),
                Some("start method question"),
            )
        }
        "ops-script" => {
            let (args, bash) = ops_args(w, false);
            return ops_start(w, &args, &bash, "ops-start snapshot 0", None);
        }
        "research" => {
            w.answer("ask q1", research_answer());
            (research_args(w), Some("submit ask q1"))
        }
        "rubric-probe" => {
            let png = png();
            let sound = w.put("sound.png", &png);
            let defect = w.put("defect.png", &png);
            w.write(
                "repo/.zodchi/roles/upright.json",
                &json!({"kind":"decisions","mode":"expert","model":"fixture-model",
                "questions":"upright.questions.json"}),
            );
            w.write("repo/.zodchi/roles/upright.questions.json", &json!([
                {"name":"upright","type":"predicate","instructions":"Is it upright?","expect":true}]));
            (
                json!({"repo":w.repo,"tmp":w.dir.join("verdicts"),"label":"shelf","role":"upright","paid":true,
                "frames":[{"file":sound,"note":"Shelf","sound":true,"defects":[]},
                          {"file":defect,"note":"Shelf","sound":false,"defects":["upright"]}]}),
                Some("submit frame 1"),
            )
        }
        "unity-check" => {
            let cli = w.tool(
                &checkout().join("scripts/e2e/fixtures/unity-cli.rs"),
                "unity-fixture",
            );
            let project = w.repo.join("Unity");
            fs::create_dir_all(project.join("ProjectSettings")).unwrap();
            let plan = w.write(
                "unity.json",
                &json!({"project":project,
                "steps":[{"command":"find_gameobjects","args":[],"expect":{"/count":3}}]}),
            );
            let args = w.write(
                "unity-args.json",
                &json!({"repo":w.repo,"cli":cli,"tmp":w.dir.join("unity-out"),"steps":plan}),
            );
            let trace = w.dir.join("unity.log");
            return w.flow_env(
                &[name, "--args", args.to_str().unwrap()],
                &[
                    ("ZODCHI_FIXTURE_UNITY_TRACE", trace.to_str().unwrap()),
                    ("ZODCHI_FLOW_CUT", "unity editor 1"),
                ],
            );
        }
        "workspace-audit" => {
            let file = w.put("inventory/file.txt", "fixture inventory\n");
            (
                json!({"root":file.parent().unwrap(),"archive":w.dir.join("archive")}),
                None,
            )
        }
        "video" => (video_args(w, false), None),
        "voiceover" => (voiceover(w), None),
        "youtube-publish" => (youtube_args(w), None),
        "candidate-acceptance" => {
            w.put(
                "repo/test.mjs",
                "import test from 'node:test'; test('fixture', () => {});\n",
            );
            w.git(&["add", "test.mjs"]);
            w.git(&["commit", "-qm", "Add the candidate test"]);
            let node = node_path(w);
            (
                json!({"repo":w.repo,"head":w.git(&["rev-parse","HEAD"]),"label":"Fixture",
                "browser":{"node":node,"executable":node,"variable":"FIXTURE_CHROME"},
                "scenarios":[{"id":"first","test":"test.mjs","frames":[]}]}),
                Some("acceptance checkout staging"),
            )
        }
        "release-acceptance" => {
            let module = w.put(
                "browser.cjs",
                "throw new Error('the fixture should stop during selection');\n",
            );
            let node = node_path(w);
            w.answer("select", json!({"scenarios":["missing"]}));
            (
                json!({"repo":w.repo,"head":w.git(&["rev-parse","HEAD"]),"label":"Fixture",
                "baseUrl":"http://127.0.0.1:9999","health":{"path":"/health","pointer":"/sha"},
                "browser":{"executable":node,"module":module},"choose":"Select the fixture.",
                "scenarios":[{"id":"first","steps":[{"id":"open","open":"/dashboard","expect":{"selector":"#summary"}}]}]}),
                Some("acceptance model select"),
            )
        }
        "player-acceptance" => {
            w.answer("select", json!({"scenarios":["missing"]}));
            (
                json!({"repo":w.repo,"label":"Fixture","choose":"Select the fixture.","scenarios":[{"id":"first",
                "steps":[{"id":"fixture","program":"src/math.mjs","args":[],"receipt":"result.json"}]}]}),
                Some("acceptance model select"),
            )
        }
        _ => unreachable!("undocumented start fixture: {name}"),
    };
    w.start(name, &args, cut)
}

pub(super) fn node_path(w: &World) -> String {
    let out = w
        .command("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

pub(super) fn png() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([0x48, 0x55, 0x90, 0xff]));
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

pub(super) fn check_start(name: &str) {
    let w = World::new();
    if name == "ops-script" && assert_ops_host_refusal(&w) {
        return;
    }
    let response = start_fixture(&w, name);
    if name == "player-acceptance" && !cfg!(windows) {
        let result = &response.code(2).result;
        assert_eq!(result["status"], "refused");
        assert!(result["reason"].as_str().unwrap().contains("Windows host"));
        assert!(w.runs(name).is_empty());
        return;
    }
    assert!(!w.runs(name).is_empty(), "{name}: {response:?}");
    let id = w.one_run(name);
    let dir = w.run(&id);
    let run = read_json(&dir.join("run.json"));
    assert_eq!(run["workflow"], name);
    assert_eq!(run["runId"], id);
    let events = jsonl(&dir.join("events.jsonl"));
    assert!(
        !events.iter().any(|event| event["kind"] == "finished"),
        "the fixture must be stopped partway through {name}"
    );
    let status = w.flow(&["status", &id]);
    status.code(0);
    assert_eq!(status.result["runId"], id);
    let observed = json!({
        "code":response.code, "status":status.result["status"],"step":status.result["step"],"event":status.result["event"],
    });
    let saved = &baseline()["runs"][name];
    if name == "research" {
        // Verify the exact artifact that represents the Flow Codex fixture on each side.
        let codex = "/inputs/pin/localConfig/codex";
        assert_eq!(
            run.pointer(codex).and_then(Value::as_str).map(Path::new),
            Some(binaries().flow_codex.as_path())
        );
        assert_eq!(
            saved["run"].pointer(codex).and_then(Value::as_str),
            Some("<checkout>/scripts/e2e/fake-codex-flow.mjs")
        );
    }
    assert_eq!(observed, saved["start"], "{name}: {response:?}");
    let saved_events = saved["events"].as_array().unwrap();
    assert_eq!(events.len(), saved_events.len(), "{name}: event count");
    for (event, recorded) in events.iter().zip(saved_events) {
        for field in ["kind", "step", "attempt"] {
            assert_eq!(event[field], recorded[field], "{name}: {field} in {event}");
        }
    }
    assert_eq!(
        response.result.is_null(),
        saved["result"].is_null(),
        "{name}: result on stdout"
    );
    for pointer in [
        "/workflow",
        "/version",
        "/status",
        "/step",
        "/event",
        "/approved",
        "/verdict",
        "/errorKind",
        "/mayHaveBeenCharged",
        "/video/decision/stage",
        "/youtube/plan/metadata/status/privacyStatus",
    ] {
        assert_eq!(
            response.result.pointer(pointer),
            saved["result"].pointer(pointer),
            "{name} {pointer}"
        );
    }
    let question = |result: &Value| {
        result["question"]
            .as_str()
            .map(|text| match result["inventorySha256"].as_str() {
                Some(digest) => {
                    assert!(text.contains(digest));
                    text.replace(digest, "<inventory-digest>")
                }
                None => text.to_string(),
            })
    };
    assert_eq!(
        question(&response.result),
        question(&saved["result"]),
        "{name}: question"
    );
    if observed["code"] == CUT_EXIT {
        assert!(
            response.err.contains("(ZODCHI_FLOW_CUT)"),
            "{name}: {response:?}"
        );
    }
}
