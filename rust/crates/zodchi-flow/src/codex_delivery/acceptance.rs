use super::{deliver, observe, Delivery, Evidence, Ledger, State};
use zodchi_core::process;

#[derive(Clone, Copy)]
pub(crate) enum Case {
    Busy,
    Idle,
    Restart,
}

#[derive(Clone, Copy)]
pub(crate) enum ReadPoint {
    BeforeQueue,
    WhileHeld,
    AfterBusy,
    AfterIdle,
    AfterRestart,
}

pub(crate) struct Readback {
    pub(crate) authority: String,
    pub(crate) thread_id: String,
    pub(crate) busy: bool,
    pub(crate) user_inputs: Vec<String>,
}

pub(crate) trait Fixture {
    type Store: Ledger;

    fn begin(&mut self, case: Case) -> Delivery;
    fn open_store(&mut self) -> Self::Store;
    fn read(&mut self, delivery: &Delivery, point: ReadPoint) -> Readback;
    fn release_busy(&mut self);
    fn restart_isolated_server(&mut self);
}

fn matches(delivery: &Delivery, read: &Readback) -> usize {
    assert_eq!(read.authority, delivery.authority);
    assert_eq!(read.thread_id, delivery.thread_id);
    read.user_inputs
        .iter()
        .filter(|input| *input == &delivery.message)
        .count()
}

fn submit(delivery: &Delivery, store: &mut impl Ledger) {
    assert_eq!(
        deliver(delivery, store, process::run),
        Ok(State::QueueAccepted),
    );
}

fn duplicate(delivery: &Delivery, store: &mut impl Ledger) {
    assert_eq!(
        deliver(delivery, store, |_, _, _, _| {
            panic!("queue launch on duplicate: fixture rows=1, actual=1, budget=0")
        }),
        Ok(State::QueueAccepted),
    );
}

fn check_read(delivery: &Delivery, read: &Readback, expected: State) {
    let inputs: Vec<_> = read.user_inputs.iter().map(String::as_str).collect();
    assert_eq!(
        observe(
            delivery,
            State::QueueAccepted,
            Evidence {
                authority: &read.authority,
                thread_id: &read.thread_id,
                user_inputs: &inputs,
            },
        ),
        Ok(expected),
    );
}

pub(crate) fn run(fixture: &mut impl Fixture) {
    let busy = fixture.begin(Case::Busy);
    let before = fixture.read(&busy, ReadPoint::BeforeQueue);
    assert!(before.busy);
    assert_eq!(matches(&busy, &before), 0);
    let mut store = fixture.open_store();
    submit(&busy, &mut store);
    duplicate(&busy, &mut store);
    let held = fixture.read(&busy, ReadPoint::WhileHeld);
    assert!(held.busy);
    assert_eq!(matches(&busy, &held), 0);
    check_read(&busy, &held, State::QueueAccepted);
    fixture.release_busy();
    let consumed = fixture.read(&busy, ReadPoint::AfterBusy);
    assert_eq!(matches(&busy, &consumed), 1);
    check_read(&busy, &consumed, State::Consumed);
    drop(store);

    let idle = fixture.begin(Case::Idle);
    let before = fixture.read(&idle, ReadPoint::BeforeQueue);
    assert!(!before.busy);
    assert_eq!(matches(&idle, &before), 0);
    let mut store = fixture.open_store();
    submit(&idle, &mut store);
    duplicate(&idle, &mut store);
    let settled = fixture.read(&idle, ReadPoint::AfterIdle);
    let expected = match matches(&idle, &settled) {
        0 => State::QueueAccepted,
        1 => State::Consumed,
        count => panic!("idle input count={count}, expected at most one"),
    };
    check_read(&idle, &settled, expected);
    drop(store);

    let restart = fixture.begin(Case::Restart);
    let before = fixture.read(&restart, ReadPoint::BeforeQueue);
    assert!(before.busy);
    assert_eq!(matches(&restart, &before), 0);
    let mut store = fixture.open_store();
    submit(&restart, &mut store);
    let held = fixture.read(&restart, ReadPoint::WhileHeld);
    assert!(held.busy);
    assert_eq!(matches(&restart, &held), 0);
    drop(store);
    fixture.restart_isolated_server();
    let mut reopened = fixture.open_store();
    duplicate(&restart, &mut reopened);
    let recovered = fixture.read(&restart, ReadPoint::AfterRestart);
    let expected = match matches(&restart, &recovered) {
        0 => State::QueueAccepted,
        1 => State::Consumed,
        count => panic!("post-restart input count={count}, expected at most one"),
    };
    check_read(&restart, &recovered, expected);
}
