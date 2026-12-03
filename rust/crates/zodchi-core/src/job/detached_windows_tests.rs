use super::{
    spawn_windows_worker, WorkerLifetime, FLOW_WINDOWS_DETACH_REFUSED, WORKER_BREAKAWAY,
    WORKER_FLAGS,
};
use std::io;

#[test]
fn caller_independent_launch_does_not_retry_windows_access_denied() {
    let mut calls = 0;
    let error = spawn_windows_worker(WorkerLifetime::CallerIndependent, |flags| {
        calls += 1;
        assert!(calls <= 1, "operation=spawn rows=1 actual={calls} budget=1");
        assert_eq!(flags, WORKER_FLAGS);
        Err::<(), _>(io::Error::from_raw_os_error(5))
    })
    .unwrap_err();

    assert_eq!(calls, 1);
    assert_eq!(error.0, FLOW_WINDOWS_DETACH_REFUSED);
}

#[test]
fn windows_launch_keeps_the_existing_ownership_modes() {
    for (lifetime, flags, deny_first) in [
        (
            WorkerLifetime::CallerIndependent,
            &[WORKER_FLAGS][..],
            false,
        ),
        (
            WorkerLifetime::AllowJobFallback,
            &[WORKER_FLAGS, WORKER_FLAGS & !WORKER_BREAKAWAY][..],
            true,
        ),
        (
            WorkerLifetime::HostOwned,
            &[WORKER_FLAGS & !WORKER_BREAKAWAY][..],
            false,
        ),
    ] {
        let mut calls = 0;
        let pid = spawn_windows_worker(lifetime, |actual_flags| {
            calls += 1;
            let budget = flags.len();
            assert!(
                calls <= budget,
                "operation=spawn rows=1 actual={calls} budget={budget}"
            );
            assert_eq!(actual_flags, flags[calls - 1]);
            if deny_first && calls == 1 {
                Err(io::Error::from_raw_os_error(5))
            } else {
                Ok(42)
            }
        })
        .unwrap();

        assert_eq!(calls, flags.len());
        assert_eq!(pid, 42);
    }
}

#[test]
fn unrelated_windows_spawn_error_is_not_a_breakaway_refusal() {
    let mut calls = 0;
    let os_error = io::Error::from_raw_os_error(2);
    let expected = os_error.to_string();
    let error = spawn_windows_worker(WorkerLifetime::AllowJobFallback, |flags| {
        calls += 1;
        assert!(calls <= 1, "operation=spawn rows=1 actual={calls} budget=1");
        assert_eq!(flags, WORKER_FLAGS);
        Err::<(), _>(io::Error::from_raw_os_error(2))
    })
    .unwrap_err();

    assert_eq!(calls, 1);
    assert_eq!(error.0, expected);
    assert_ne!(error.0, FLOW_WINDOWS_DETACH_REFUSED);
}
