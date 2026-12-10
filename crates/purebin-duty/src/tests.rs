//! The idle duty's rules, on the host (`cargo test -p purebin-duty`).

use super::*;

const MS: u64 = 1_000_000;

/// A pace whose subsystems acted at `at` for 1 ms, with 5 events counted,
/// and did something or not.
fn after(at: u64, did: bool) -> Pace {
    let mut p = Pace::new();
    p.acted(at, at + MS, 5, did);
    p
}

/// Nothing runs, nothing waits, nobody expects work.
fn quiet() -> View {
    View::default()
}

/// Threads run on other cores.
fn busy() -> View {
    View {
        elsewhere: true,
        ..quiet()
    }
}

#[test]
fn never_acted_is_due() {
    let p = Pace::new();
    assert!(p.due(0, 0, &quiet()));
    assert!(p.due(0, 0, &busy()));
    assert!(!p.settled(0));
}

#[test]
fn work_that_did_something_goes_on() {
    let p = after(10 * MS, true);
    assert!(p.due(11 * MS, 5, &quiet()));
    assert!(p.due(11 * MS, 5, &busy()));
    // At once when alone, after a pause while others need the lock.
    assert_eq!(p.next(11 * MS, 5, &quiet()), 11 * MS);
    assert_eq!(p.next(11 * MS, 5, &busy()), 11 * MS + STEP_PAUSE_NS);
}

#[test]
fn found_nothing_waits_for_an_event() {
    let p = after(10 * MS, false);
    assert!(p.settled(5));
    for v in [quiet(), busy()] {
        assert!(!p.due(20 * MS, 5, &v));
        assert_eq!(p.next(20 * MS, 5, &v), 10 * MS + IDLE_POLL_NS);
        assert!(p.due(20 * MS, 6, &v));
        assert_eq!(p.next(20 * MS, 6, &v), 20 * MS);
    }
}

/// The step took 1 ms: while threads run elsewhere, events wait until 3 ms
/// after it began; alone, they don't.
#[test]
fn events_wait_out_the_rest_while_threads_run_elsewhere() {
    let p = after(10 * MS, false);
    assert!(!p.due(12 * MS, 6, &busy()));
    assert_eq!(p.next(12 * MS, 6, &busy()), 13 * MS);
    assert!(p.due(13 * MS, 6, &busy()));
    assert!(p.due(12 * MS, 6, &quiet()));
    assert_eq!(p.next(12 * MS, 6, &quiet()), 12 * MS);
}

/// Alone, a near deadline is waited for: a program sleeping briefly isn't
/// idle.
#[test]
fn a_near_deadline_holds_them_while_alone() {
    let p = after(10 * MS, false);
    let soon = View {
        earliest: Some(15 * MS),
        ..quiet()
    };
    assert!(!p.due(12 * MS, 6, &soon));
    assert_eq!(p.next(12 * MS, 6, &soon), 10 * MS + IDLE_POLL_NS);
    let later = View {
        earliest: Some(12 * MS + IDLE_SOON_NS + 1),
        ..quiet()
    };
    assert!(p.due(12 * MS, 6, &later));
}

#[test]
fn asked_again_every_idle_poll() {
    let p = after(10 * MS, false);
    let soon = View {
        earliest: Some(10 * MS + IDLE_POLL_NS + 1),
        ..quiet()
    };
    for v in [quiet(), busy(), soon] {
        assert!(!p.due(10 * MS + IDLE_POLL_NS - 1, 5, &v));
        assert!(p.due(10 * MS + IDLE_POLL_NS, 5, &v));
    }
}

#[test]
fn batches_only_while_no_thread_runs() {
    assert_eq!(Pace::batch_end(MS, &quiet()), MS + BATCH_NS);
    let v = View {
        earliest: Some(5 * MS),
        ..quiet()
    };
    assert_eq!(Pace::batch_end(MS, &v), 5 * MS);
    let v = View {
        elsewhere: true,
        ..quiet()
    };
    assert_eq!(Pace::batch_end(MS, &v), MS);
}

#[test]
fn finishes_only_when_nothing_can_happen() {
    let p = after(0, false);
    assert_eq!(decide(&quiet(), MS, &p, 5, false), Then::Finish);
}

/// A runnable thread in the snapshot keeps the kernel going: the end is
/// never decided from facts read at different moments (a deadline read
/// before the lock, a runnable thread after).
#[test]
fn a_runnable_thread_keeps_it_going() {
    let p = after(0, false);
    let v = View {
        runnable: true,
        ..quiet()
    };
    assert_eq!(decide(&v, MS, &p, 5, false), Then::Wait(IDLE_POLL_NS));
}

#[test]
fn what_keeps_it_going() {
    let p = after(0, false);
    for v in [
        View {
            elsewhere: true,
            ..quiet()
        },
        View {
            program_waits_for_host: true,
            ..quiet()
        },
        View {
            earliest: Some(50 * MS),
            ..quiet()
        },
    ] {
        assert!(
            matches!(decide(&v, MS, &p, 5, false), Then::Wait(_)),
            "{v:?}"
        );
    }
    assert!(matches!(decide(&quiet(), MS, &p, 5, true), Then::Wait(_)));
}

#[test]
fn unsettled_subsystems_keep_it_going() {
    // An event since they found nothing: they act before any end.
    let p = after(0, false);
    assert_eq!(decide(&quiet(), 2 * MS, &p, 6, false), Then::Wait(2 * MS));
    // Their work did something: they go on.
    let p = after(0, true);
    assert_eq!(decide(&quiet(), MS, &p, 5, false), Then::Wait(MS));
}

#[test]
fn waits_for_its_own_threads_deadline() {
    let p = after(0, false);
    let v = View {
        earliest: Some(5 * MS),
        mine: Some(7 * MS),
        ..quiet()
    };
    assert_eq!(decide(&v, MS, &p, 5, false), Then::Wait(7 * MS));
    // Another core's thread's deadline is that core's.
    let v = View {
        earliest: Some(5 * MS),
        ..quiet()
    };
    assert_eq!(decide(&v, MS, &p, 5, false), Then::Wait(IDLE_POLL_NS));
}
