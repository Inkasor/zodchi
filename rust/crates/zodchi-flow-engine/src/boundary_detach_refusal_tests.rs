use super::*;
#[test]
fn strict_refusal_reaches_the_operator_before_a_worker_result_is_written() {
    let home = crate::checks::temp_dir("boundary-refusal", "contract").unwrap();
    let id = "test-detach";
    let journal =
        Journal::create(&home, id, &json!({"workflow":"code-package","runId":id})).unwrap();
    let error =
        zodchi_core::util::GatewayError(zodchi_core::job::FLOW_WINDOWS_DETACH_REFUSED.into());
    let result = flow_spawn_failure(&journal, id, error);
    assert!(result.is_err());
    assert!(!journal.file("worker-result.json").exists());
    crate::checks::remove(&home);
}
