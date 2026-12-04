use super::*;
use std::sync::Arc;
use std::time::Duration;

/// Messages of failed jobs, all tests (each looks for its own tag).
static FAILS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A job that notes what it does in a shared queue, as the card's queue
/// would see it.
struct Fake {
    fence: u64,
    queue: Arc<Mutex<Vec<String>>>,
    sleep_ms: u64,
    outcome: Outcome,
    signalled: bool,
}

#[derive(Clone, Copy)]
enum Outcome {
    Sent,
    Error(&'static str),
    PanicBeforeSignal,
    PanicAfterSignal,
}

impl Fake {
    fn new(fence: u64, queue: &Arc<Mutex<Vec<String>>>) -> Fake {
        Fake {
            fence,
            queue: queue.clone(),
            sleep_ms: 0,
            outcome: Outcome::Sent,
            signalled: false,
        }
    }

    fn note(&self, what: String) {
        self.queue.lock().unwrap().push(what);
    }
}

impl Work for Fake {
    fn fence(&self) -> Option<u64> {
        Some(self.fence)
    }

    fn run(&mut self) -> Result<(), String> {
        assert!(SENDING.with(Cell::get), "a job ran off the sending thread");
        std::thread::sleep(Duration::from_millis(self.sleep_ms));
        if let Outcome::PanicBeforeSignal = self.outcome {
            panic!("before the signal");
        }
        self.note(format!("lists {}", self.fence));
        self.note(format!("signal {}", self.fence));
        self.signalled = true;
        match self.outcome {
            Outcome::PanicAfterSignal => panic!("after the signal"),
            Outcome::Error(tag) => Err(format!(
                "a submission sent ahead could not be followed by a signal ({tag})"
            )),
            _ => Ok(()),
        }
    }

    fn rescue(&mut self) {
        if !self.signalled {
            self.note(format!("rescue signal {}", self.fence));
            self.signalled = true;
        }
    }

    fn failed(what: &str) {
        FAILS.lock().unwrap().push(what.to_string());
    }
}

fn sender() -> &'static Sender<Fake> {
    Box::leak(Box::new(Sender::new("victory-send-test")))
}

fn queue() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

#[test]
fn jobs_go_in_order_and_other_work_comes_after_them() {
    let s = sender();
    let q = queue();
    for fence in 1..=6 {
        let mut job = Fake::new(fence, &q);
        // Slow jobs: without the wait the caller's own work overtakes them.
        job.sleep_ms = 5;
        assert!(s.hand_over(job).is_ok());
    }
    s.wait_idle();
    q.lock().unwrap().push("other".to_string());
    let seen = q.lock().unwrap().clone();
    let mut want: Vec<String> = (1..=6)
        .flat_map(|f| [format!("lists {f}"), format!("signal {f}")])
        .collect();
    want.push("other".to_string());
    assert_eq!(seen, want);
    let st = s.take_stats();
    assert_eq!(st[JOBS], 6);
    assert_eq!(st[DISORDER], 0);
    assert!(st[WAITS] >= 1, "the wait found nothing outstanding");
}

#[test]
fn the_wait_returns_at_once_with_nothing_handed_over() {
    let s = sender();
    let began = Instant::now();
    s.wait_idle();
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(s.take_stats()[WAITS], 0);
}

#[test]
fn a_wait_on_the_sending_thread_returns_at_once() {
    struct Waits(&'static Sender<Waits>);
    impl Work for Waits {
        fn fence(&self) -> Option<u64> {
            Some(1)
        }
        fn run(&mut self) -> Result<(), String> {
            // Would deadlock if the thread waited for its own queue.
            self.0.wait_idle();
            Ok(())
        }
        fn rescue(&mut self) {}
        fn failed(_: &str) {}
    }
    let s: &'static Sender<Waits> = Box::leak(Box::new(Sender::new("victory-send-test-self")));
    s.hand_over(Waits(s)).ok().unwrap();
    s.wait_idle();
    assert_eq!(s.take_stats()[JOBS], 1);
}

#[test]
fn a_panic_before_the_signal_is_signalled_booked_and_said() {
    let s = sender();
    let q = queue();
    let mut bad = Fake::new(1, &q);
    bad.outcome = Outcome::PanicBeforeSignal;
    s.hand_over(bad).ok().unwrap();
    s.hand_over(Fake::new(2, &q)).ok().unwrap();
    // Returns: the panicked job was booked as done, and the thread lives on.
    s.wait_idle();
    assert_eq!(
        *q.lock().unwrap(),
        ["rescue signal 1", "lists 2", "signal 2"]
    );
    assert!(FAILS.lock().unwrap().iter().any(|f| f.contains("panicked")));
    assert_eq!(s.take_stats()[FAILED], 1);
}

#[test]
fn a_panic_after_the_signal_does_not_signal_twice() {
    let s = sender();
    let q = queue();
    let mut bad = Fake::new(3, &q);
    bad.outcome = Outcome::PanicAfterSignal;
    s.hand_over(bad).ok().unwrap();
    s.wait_idle();
    assert_eq!(*q.lock().unwrap(), ["lists 3", "signal 3"]);
}

#[test]
fn a_failed_signal_ends_the_run_after_the_job_is_booked() {
    let s = sender();
    let q = queue();
    let mut bad = Fake::new(1, &q);
    bad.outcome = Outcome::Error("signal-refused-tag");
    s.hand_over(bad).ok().unwrap();
    s.hand_over(Fake::new(2, &q)).ok().unwrap();
    s.wait_idle();
    assert!(FAILS.lock().unwrap().iter().any(
        |f| f.contains("signal-refused-tag") && f.contains("could not be followed by a signal")
    ));
    assert_eq!(q.lock().unwrap().len(), 4);
}

#[test]
fn a_job_out_of_order_is_counted_and_still_sent() {
    let s = sender();
    let q = queue();
    s.hand_over(Fake::new(5, &q)).ok().unwrap();
    s.hand_over(Fake::new(4, &q)).ok().unwrap();
    s.wait_idle();
    assert_eq!(q.lock().unwrap().len(), 4);
    assert_eq!(s.take_stats()[DISORDER], 1);
}

#[test]
fn rising_fences_are_in_order_and_repeats_are_not() {
    let mut last = 0;
    assert!(in_order(&mut last, 1));
    assert!(in_order(&mut last, 3));
    assert!(!in_order(&mut last, 3));
    assert!(!in_order(&mut last, 2));
    assert!(in_order(&mut last, 4));
}

#[test]
fn many_waiters_from_other_threads_all_come_after() {
    let s = sender();
    let q = queue();
    for fence in 1..=3 {
        let mut job = Fake::new(fence, &q);
        job.sleep_ms = 10;
        s.hand_over(job).ok().unwrap();
    }
    let waiters: Vec<_> = (0..4)
        .map(|i| {
            let q = q.clone();
            std::thread::spawn(move || {
                s.wait_idle();
                q.lock().unwrap().push(format!("other {i}"));
            })
        })
        .collect();
    for w in waiters {
        w.join().unwrap();
    }
    let seen = q.lock().unwrap().clone();
    assert_eq!(
        seen[..6],
        [
            "lists 1", "signal 1", "lists 2", "signal 2", "lists 3", "signal 3"
        ]
    );
    assert_eq!(seen.len(), 10);
}

#[test]
fn a_ticket_waits_only_for_jobs_handed_over_before_it() {
    let s = sender();
    let q = queue();
    let mut first = Fake::new(1, &q);
    first.sleep_ms = 5;
    s.hand_over(first).ok().unwrap();
    let ticket = s.handed();
    let mut later = Fake::new(2, &q);
    later.sleep_ms = 400;
    s.hand_over(later).ok().unwrap();
    let began = Instant::now();
    s.wait_done(ticket);
    assert!(
        began.elapsed() < Duration::from_millis(300),
        "waited for a job after the ticket"
    );
    assert_eq!(*q.lock().unwrap(), ["lists 1", "signal 1"]);
    s.wait_idle();
    assert_eq!(s.take_stats()[JOBS], 2);
}

#[test]
fn the_wait_returns_only_after_the_fence_was_signalled() {
    let s = sender();
    let q = queue();
    let mut job = Fake::new(7, &q);
    job.sleep_ms = 60;
    s.hand_over(job).ok().unwrap();
    let began = Instant::now();
    s.wait_idle();
    assert!(
        began.elapsed() >= Duration::from_millis(50),
        "returned before the job signalled"
    );
    assert_eq!(*q.lock().unwrap(), ["lists 7", "signal 7"]);
}

#[test]
fn a_thread_that_cannot_be_made_runs_the_job_inline_once() {
    // As if `Builder::spawn` had refused: the thread is marked unstartable.
    let s: &'static Sender<Inline> = Box::leak(Box::new(Sender::new("victory-send-test-inline")));
    assert!(s.started.set(false).is_ok());
    let ran = Arc::new(Mutex::new(0));
    assert_eq!(s.hand_over_or_run(Inline(ran.clone())), Ok(()));
    assert_eq!(*ran.lock().unwrap(), 1);
    assert_eq!(
        s.take_stats()[JOBS],
        0,
        "a job run inline is not the thread's"
    );
}

struct Inline(Arc<Mutex<u32>>);

impl Work for Inline {
    fn fence(&self) -> Option<u64> {
        Some(1)
    }
    fn run(&mut self) -> Result<(), String> {
        *self.0.lock().unwrap() += 1;
        Ok(())
    }
    fn rescue(&mut self) {}
    fn failed(_: &str) {}
}

#[test]
fn the_switch_is_off_unless_the_variable_is_one() {
    let wanted = std::env::var_os("VICTORY_SEND_THREAD").is_some_and(|v| v == "1");
    assert_eq!(on(), wanted);
}
