use super::{
    args_for, attachment, check, draft, equal, facts, flow, observed_prompts, path_text, read_json,
    record_flow, required_text, resume, turn_prompt, FlowWorld, STUB,
};
use serde_json::json;
use std::{fs, io, path::Path};
use zodchi_core::util::sha256_hex;

pub fn flow_design_brief_level(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let name = "flow-design-brief-level";
    record_flow(bin, out, scratch, name, name, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let output = w.dir.join("level-brief.md");
        let args = args_for(w, &f, &output, json!({}))?;
        f.answer("facts 1", &facts(STUB.trim()))?;
        f.answer(
            "draft",
            &draft("Check the boundary.\nLevel: prototype", json!([])),
        )?;
        let mut nit = FlowWorld::finding("F1");
        nit["severity"] = json!("nit");
        f.answer("review", &FlowWorld::review("approved", vec![nit]))?;

        let (code, stopped) = flow(
            w,
            exe,
            &[
                "design-brief",
                "--args",
                path_text(&args)?,
                "--level",
                "working",
            ],
            &[],
            None,
        )?;
        let id = required_text(&stopped, "runId")?;
        let journal = w.zhome.join("flows").join(id);
        let pin_path = journal.join("run.json");
        let pin = read_json(&pin_path)?;
        equal(
            w,
            "the design run uses the carrier pin",
            pin["inputs"]["projectLevel"].clone(),
            json!("working"),
        )?;
        check(
            w,
            "a model declaration stops before architecture review or publication",
            code == 2
                && stopped["projectLevel"] == "working"
                && stopped["stoppedAt"] == "invalid answer at draft"
                && required_text(&stopped, "infra")?
                    .starts_with("The design draft must not contain a Level: declaration.")
                && !output.try_exists()?
                && f.steps()? == ["facts 1", "draft"],
        )?;

        let corrected = draft("Check the boundary.", json!([]));
        let markdown = required_text(&corrected, "markdown")?;
        f.answer("draft", &corrected)?;
        let (code, waiting) = flow(
            w,
            exe,
            &["design-brief", "--resume", id, "--rerun", "draft"],
            &[],
            None,
        )?;
        equal(
            w,
            "the reviewed candidate still waits for the owner",
            json!([code, waiting["status"], waiting["projectLevel"]]),
            json!([2, "waiting", "working"]),
        )?;
        let expected = format!("<!-- design-brief: clamp -->\nLevel: working\n{markdown}\n");
        let candidate = journal.join("candidate.md");
        check(
            w,
            "the candidate is marked and levelled, but not yet published",
            fs::read(&candidate)? == expected.as_bytes() && !output.try_exists()?,
        )?;

        let reply = w.dir.join("reply.txt");
        fs::write(&reply, "accept")?;
        let (code, _) = flow(
            w,
            exe,
            &["reply", id, "--file", path_text(&reply)?],
            &[],
            None,
        )?;
        check(w, "the normal reply command records acceptance", code == 0)?;
        let (code, result) = resume(w, exe, id, &[], None)?;
        equal(
            w,
            "the published brief and structured handoff name the same level",
            json!([
                code,
                result["approved"],
                result["projectLevel"],
                result["path"],
                result["reviewedSha256"]
            ]),
            json!([0, true, "working", output, sha256_hex(&expected)]),
        )?;
        check(
            w,
            "publication and the journal candidate contain the exact hashed bytes",
            fs::read(&output)? == expected.as_bytes()
                && fs::read(&candidate)? == expected.as_bytes(),
        )?;
        let (code, replay) = resume(w, exe, id, &[], None)?;
        check(w, "the completed run reopens successfully", code == 0)?;
        equal(
            w,
            "finished replay returns the stored result",
            replay,
            result,
        )?;

        let turns = observed_prompts(w, observations, &f, "levelledPrompts")?;
        let steps = ["facts 1", "draft", "draft", "review"];
        for (index, (step, prompt)) in turns.iter().enumerate() {
            let actual = index + 1;
            let budget = steps.len();
            check(
                w,
                &format!(
                    "operation: model turns; rows: {budget}; actual: {actual}; budget: {budget}"
                ),
                actual <= budget,
            )?;
            check(
                w,
                "the turn is the next expected step",
                step == steps[index],
            )?;
            check(
                w,
                "the carrier tells each role the pinned level once",
                prompt
                    .matches("<zodchi-project-level>\nProject level: working\n")
                    .count()
                    == 1,
            )?;
        }
        check(
            w,
            "all expected model turns ran",
            turns.len() == steps.len(),
        )?;
        check(
            w,
            "the architect receives the title-first Markdown, not the publication header",
            attachment(turn_prompt(&turns, "review")?, "brief.md") == Some(markdown),
        )
    })
}
