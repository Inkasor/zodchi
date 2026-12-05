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

// The fixture launcher is itself run with stdout piped by the regression test.
#[cfg(any(windows, unix))]
#[test]
fn detached_pipe_fixture_launcher() {
    if std::env::var_os("ZODCHI_PIPE_FIXTURE").is_none() {
        return;
    }
    let args = vec!["detached_pipe_fixture_worker".into(), "--nocapture".into()];
    #[cfg(windows)]
    fn stdout_inheritable() -> bool {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(which: u32) -> *mut c_void;
            fn GetHandleInformation(handle: *mut c_void, flags: *mut u32) -> i32;
        }
        let mut flags = 0;
        unsafe {
            assert_ne!(
                GetHandleInformation(GetStdHandle(-11_i32 as u32), &mut flags),
                0
            );
        }
        flags & 1 != 0
    }
    #[cfg(windows)]
    assert!(stdout_inheritable());
    let mut child = super::spawn_flow_worker(&args, true).unwrap();
    #[cfg(windows)]
    assert!(stdout_inheritable());
    println!("fixture-pid:{}", child.id());
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

#[cfg(any(windows, unix))]
#[test]
fn detached_pipe_fixture_worker() {
    if std::env::var_os("ZODCHI_PIPE_FIXTURE").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(15));
    }
}

#[cfg(any(windows, unix))]
#[test]
fn detached_worker_does_not_hold_callers_stdout_pipe() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let mut launcher = Command::new(std::env::current_exe().unwrap())
        .arg("detached_pipe_fixture_launcher")
        .arg("--nocapture")
        .env("ZODCHI_PIPE_FIXTURE", "1")
        .env("ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = launcher.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let result = output.read_to_string(&mut text).map(|_| text);
        let _ = tx.send(result);
    });
    let text = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("caller stdout did not reach EOF")
        .unwrap();
    assert!(launcher.wait().unwrap().success());
    let pid: u32 = text
        .lines()
        .find_map(|line| line.split("fixture-pid:").nth(1)?.trim().parse().ok())
        .expect("fixture did not report its worker");
    assert_eq!(crate::process::probe(pid), crate::process::Probe::Alive);
}
