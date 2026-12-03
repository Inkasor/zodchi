use super::{
    require_workflow, Entry, Launch, ShutdownClaim, ShutdownHooks, StatusHooks, NO_STATUS,
};
use crate::{
    control,
    input::{self, Reply, ReplyRun},
    journal::Journal,
    Exit,
};
use serde_json::Value;
use zodchi_core::util::Result;
use zodchi_flow_code_package as package;

pub(crate) use package::start_child;

pub(super) const ENTRY: Entry = Entry {
    dry_run: Some(|args| package::dry_run(args, require_workflow)),
    status: StatusHooks {
        details: Some(|run, events, result| {
            package::credits(
                run,
                events,
                result,
                input::MAX_TEXT_CHARS,
                input::MAX_INPUT_BYTES,
            )
        }),
        ..NO_STATUS
    },
    handle_reply: Some(handle_reply),
    remark: Some(package::queue_remark),
    allows_budget_extension: true,
    shutdown: Some(ShutdownHooks {
        pin_claim: |run, id| ShutdownClaim::for_shutdown(run, id),
        findings: package::recorded_findings,
        unknown_files: package::unknown_shutdown_files,
        candidate: package::shutdown_candidate,
    }),
    ..Entry::new(
        package::WORKFLOW,
        package::VERSION,
        start_entry,
        package::resume,
    )
};

/// Starts a new run from its arguments: the gate, then the journal, the claim and the machine.
pub fn start(args: &Value) -> Result<Exit> {
    if zodchi_flow_engine::journal::owner_delivery::owner_start_pending() {
        start_detached(args)
    } else {
        package::start(args, require_workflow)
    }
}

pub fn start_detached(args: &Value) -> Result<Exit> {
    package::start_detached(args, control::launch_start, require_workflow)
}

fn start_entry(args: &Value, launch: Option<Launch>) -> Result<Exit> {
    if launch.is_some() {
        start_detached(args)
    } else {
        start(args)
    }
}

fn handle_reply(journal: &mut Journal, target: &ReplyRun<'_>, reply: &Reply<'_>) -> Result<Exit> {
    package::handle_reply(
        journal,
        package::ReplyInput {
            id: target.id,
            config: target.config,
            run: target.run,
            file: reply.file,
            allow_files: reply.allow_files,
            answered: reply.answered,
            no_new_decisions: reply.no_new_decisions,
        },
        &package::ReplyHooks {
            check_reply_open: input::check_reply_open,
            no_scope_wait: input::no_scope_wait,
            read_input: input::read_input,
            private_places: input::private_places,
            record_answer: input::record_answer,
            max_chars: input::MAX_TEXT_CHARS,
            max_bytes: input::MAX_INPUT_BYTES,
        },
        |journal, file, approval| {
            let scrubber = zodchi_flow_engine::input_common::Scrubber::for_owner_input(
                target.config,
                target.run,
            )?;
            input::record_package_reply(journal, target, file, reply, approval, &scrubber)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn code_package_file_forms_use_reply_input_limits() {
        let run = json!({"workflow": "code-package", "inputs": {"args": {"isolated": true}}});
        for waiting in [
            json!({"reason": "writer continuation limit", "question": "grant"}),
            json!({"reason": "check fix limit", "question": "grant fixes"}),
            json!({"reason": "writer no progress", "question": "progress"}),
            json!({"reason": "not-converging", "question": "convergence"}),
            json!({"reason": "review round limit", "question": "round limit"}),
            json!({"reason": "review gaps", "question": "gaps", "gaps": [{"id": "g1-1"}]}),
            json!({"reason": "scope", "question": "scope", "scope": ["extra.txt"]}),
            json!({"reason": "protected change", "question": "protected", "scope": ["tests/x"]}),
            json!({"reason": "writer question", "question": "question"}),
            json!({"reason": "candidate privacy choice", "question": "privacy"}),
        ] {
            let mut event = waiting;
            event["kind"] = json!("waiting");
            let mut status = json!({"runId": "run", "status": "waiting"});
            (ENTRY.status.details.unwrap())(&run, &[event], &mut status);
            let form = &status["answerForm"];
            assert_eq!(form["maxChars"], input::MAX_TEXT_CHARS, "{form}");
            assert_eq!(form["maxBytes"], input::MAX_INPUT_BYTES, "{form}");
            let rendered = form.to_string();
            assert!(
                rendered.contains(&input::MAX_TEXT_CHARS.to_string()),
                "{form}"
            );
            assert!(
                rendered.contains(&input::MAX_INPUT_BYTES.to_string()),
                "{form}"
            );
        }
    }

    #[test]
    fn privacy_form_separates_file_contents_from_command_arguments() {
        let run = json!({"workflow": "code-package", "inputs": {"args": {"isolated": true}}});
        let event =
            json!({"kind": "waiting", "reason": "candidate privacy choice", "question": "privacy"});
        let mut status = json!({"runId": "run", "status": "waiting"});
        (ENTRY.status.details.unwrap())(&run, &[event], &mut status);
        let form = &status["answerForm"];
        assert_eq!(form["options"], json!(["allow", "revise"]));
        assert_eq!(form["flags"], json!([]));
        assert_eq!(form["command"], "zodchi flow reply run --file <answer.txt>");
        assert_eq!(
            form["closeCommand"],
            json!(["zodchi", "flow", "close", "run", "--reason", "<text>"])
        );
        let template = form["template"].as_str().unwrap();
        assert!(template.contains("line: <file:line:digest> (required, repeatable)"));
        assert!(template.contains("line: <file:line> (required, repeatable)"));
        assert!(template.contains(&input::MAX_TEXT_CHARS.to_string()));
        assert!(template.contains(&input::MAX_INPUT_BYTES.to_string()));
    }
}
