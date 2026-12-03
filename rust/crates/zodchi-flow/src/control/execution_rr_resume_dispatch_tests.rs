use super::*;

#[test]
fn rr_4d_foreground_and_detached_resume_choose_the_existing_execution_paths() {
    assert_eq!(
        choose_resume_dispatch(
            false,
            None,
            || false,
            || panic!("foreground resume need not inspect the result file"),
        ),
        ResumeDispatch::Foreground
    );
    assert_eq!(
        choose_resume_dispatch(true, None, || false, || false),
        ResumeDispatch::Detached
    );
    assert_eq!(
        choose_resume_dispatch(true, None, || false, || true),
        ResumeDispatch::Foreground
    );
    assert_eq!(
        choose_resume_dispatch(
            true,
            None,
            || true,
            || panic!("a live worker goes to status before the detached launch check"),
        ),
        ResumeDispatch::Status
    );
}

#[test]
fn rr_4d_shutdown_hold_never_falls_through_to_legacy_or_normal_resume() {
    let hold = json!({
        "status": "stopped",
        "stoppedAt": "review repair shutdown",
        "unknownOutcome": "rr fixture",
        "unknownOutcomeFiles": ["fixture.rs"],
        "unknownModelOutcome": "rr model fixture",
        "claimLeftOpen": "fixture claim",
        "previousResult": {"approved": true, "verdict": "approved"},
        "infra": "Repair shutdown has unresolved effects.",
    });
    let exit = after_shutdown(
        dispatch_shutdown_locked(
            &mut (),
            |_| {
                Ok(Some(Exit {
                    code: 2,
                    result: hold.clone(),
                }))
            },
            |_| panic!("repair hold must not run legacy shutdown"),
        ),
        || panic!("shutdown hold must not reach status, launch, or registry resume"),
    )
    .expect("return shutdown hold unchanged");
    assert_eq!(exit.code, 2);
    assert_eq!(exit.result, hold);
}

#[test]
fn rr_4d_only_two_shutdown_fallthroughs_allow_normal_resume() {
    let mut calls = Vec::new();
    let outcome = dispatch_shutdown_locked(
        &mut calls,
        |calls| {
            calls.push("repair");
            Ok(None)
        },
        |calls| {
            calls.push("legacy");
            Ok(None)
        },
    );
    let exit = after_shutdown(outcome, || {
        calls.push("normal resume");
        Ok(Exit {
            code: 0,
            result: json!({"approved": true}),
        })
    })
    .expect("normal resume");
    assert_eq!(exit.code, 0);
    assert_eq!(calls, ["repair", "legacy", "normal resume"]);
}

#[test]
fn rr_4d_shutdown_dispatch_propagates_an_error_without_fallthrough() {
    let error = after_shutdown(
        dispatch_shutdown_locked(
            &mut (),
            |_| Err(GatewayError("fixture shutdown error".into())),
            |_| panic!("repair dispatch error must not run legacy shutdown"),
        ),
        || panic!("shutdown dispatch error must not run normal resume"),
    )
    .err()
    .expect("propagate shutdown dispatch error");
    assert_eq!(error.0, "fixture shutdown error");
}
