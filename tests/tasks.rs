//! Background tasks with the real runner, which is forge itself.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use forge::tasks::{State, Task, Tasks};

fn tasks(dir: &Path) -> Tasks {
    Tasks::new(dir, "s1", PathBuf::from(env!("CARGO_BIN_EXE_forge")))
}

async fn start(tasks: &Tasks, dir: &Path, command: &str) -> Task {
    let args = vec!["-c".into(), command.into()];
    tasks.start(command, Path::new("bash"), args, dir).await.unwrap()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(15), "waited too long for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn ended(tasks: &Tasks, id: &str) -> Task {
    let find = || tasks.list().into_iter().find(|t| t.id == id).unwrap();
    until("the task to end", || !find().is_running()).await;
    find()
}

fn code(task: &Task) -> Option<i32> {
    match &task.state {
        State::Ended(end) => end.exit_code,
        other => panic!("{other:?}"),
    }
}

/// Whether a process is there and not just waiting to be collected.
fn alive(pid: &str) -> bool {
    let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", pid]).output().unwrap();
    let state = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    !state.is_empty() && !state.starts_with('Z')
}

async fn pid_in(path: &Path) -> String {
    until("a process id", || std::fs::read_to_string(path).is_ok_and(|t| t.ends_with('\n'))).await;
    std::fs::read_to_string(path).unwrap().trim().to_owned()
}

#[tokio::test]
async fn the_whole_output_and_the_exit_code_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let tasks = tasks(dir.path());
    let first = start(&tasks, dir.path(), "seq 1 20000; echo bad >&2; printf '\\xff'; exit 3").await;
    let second = start(&tasks, dir.path(), "true").await;
    assert_eq!((first.id.as_str(), second.id.as_str()), ("t1", "t2"));
    let first = ended(&tasks, "t1").await;
    assert_eq!(code(&first), Some(3));
    let log = std::fs::read(first.log()).unwrap();
    assert!(log.starts_with(b"1\n2\n") && log.ends_with(b"20000\nbad\n\xff"));
    assert_eq!(first.tail(2), "bad\n\u{fffd}");
    assert_eq!(code(&ended(&tasks, "t2").await), Some(0));
}

#[tokio::test]
async fn a_task_outlives_what_started_it_and_has_no_key() {
    let dir = tempfile::tempdir().unwrap();
    // A runtime that ends, as a worker does.
    let path = dir.path().to_owned();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // SAFETY: nothing in this test program reads this variable.
        unsafe { std::env::set_var("SOME_API_KEY", "hunter2") };
        runtime.block_on(async { start(&tasks(&path), &path, "sleep 0.5; env; echo done").await });
    })
    .join()
    .unwrap();
    let task = ended(&tasks(dir.path()), "t1").await;
    assert_eq!(code(&task), Some(0));
    let log = std::fs::read_to_string(task.log()).unwrap();
    assert!(log.ends_with("done\n") && !log.contains("hunter2"), "{log}");
}

#[tokio::test]
async fn stopping_ends_all_of_it_and_kills_what_will_not_go() {
    let dir = tempfile::tempdir().unwrap();
    let tasks = tasks(dir.path());
    start(&tasks, dir.path(), "trap 'echo bye; exit 0' TERM; sleep 100 & echo $! > child; wait").await;
    start(&tasks, dir.path(), "trap '' TERM; echo $$ > stubborn; while :; do sleep 0.1; done").await;
    let (child, stubborn) = (pid_in(&dir.path().join("child")).await, pid_in(&dir.path().join("stubborn")).await);
    let (polite, deaf) = tokio::join!(tasks.stop("t1"), tasks.stop("t2"));
    for task in [polite.as_ref().unwrap(), deaf.as_ref().unwrap()] {
        assert!(matches!(&task.state, State::Ended(end) if end.stopped), "{:?}", task.state);
    }
    assert_eq!(polite.unwrap().tail(1), "bye", "it was asked first");
    until("both to be gone", || !alive(&child) && !alive(&stubborn)).await;
    assert!(tasks.stop("t9").await.unwrap_err().contains("no task t9"));
    assert!(tasks.stop("t1").await.is_ok(), "stopping twice is fine");
}

#[tokio::test]
async fn what_a_command_leaves_behind_does_not_keep_the_task_running() {
    let dir = tempfile::tempdir().unwrap();
    let tasks = tasks(dir.path());
    start(&tasks, dir.path(), "sleep 100 & echo $! > child; echo started").await;
    assert_eq!(code(&ended(&tasks, "t1").await), Some(0));
    let child = pid_in(&dir.path().join("child")).await;
    until("the child to be gone", || !alive(&child)).await;
    // And one that closes its output is not over yet.
    start(&tasks, dir.path(), "exec >&- 2>&-; sleep 1; exit 4").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(tasks.list()[1].is_running());
    assert_eq!(code(&ended(&tasks, "t2").await), Some(4));
}

#[tokio::test]
async fn a_task_whose_runner_died_is_lost_and_one_that_cannot_start_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let tasks = tasks(dir.path());
    // The runner is the parent of the shell.
    start(&tasks, dir.path(), "echo $PPID > runner; while sleep 0.1; do echo x; done").await;
    let runner = pid_in(&dir.path().join("runner")).await;
    assert!(tasks.list()[0].is_running());
    std::process::Command::new("kill").args(["-9", &runner]).status().unwrap();
    assert_eq!(ended(&tasks, "t1").await.state, State::Lost);

    let none = tasks.start("x", Path::new("/no/such/shell"), Vec::new(), dir.path()).await.unwrap();
    let State::Ended(end) = ended(&tasks, &none.id).await.state else { panic!() };
    assert!(end.words().starts_with("could not start"), "{}", end.words());
}

#[tokio::test]
async fn looking_all_the_time_does_not_keep_a_runner_from_its_lock() {
    let dir = tempfile::tempdir().unwrap();
    let tasks = tasks(dir.path());
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lookers: Vec<_> = (0..2)
        .map(|_| {
            let (tasks, stop) = (tasks.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    assert!(tasks.list().iter().all(|t| t.state != State::Lost));
                }
            })
        })
        .collect();
    for _ in 0..5 {
        let task = start(&tasks, dir.path(), "sleep 0.05").await;
        assert_eq!(code(&ended(&tasks, &task.id).await), Some(0));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    lookers.into_iter().for_each(|l| l.join().unwrap());
}

#[tokio::test]
async fn sixteen_at_once_are_enough() {
    let dir = tempfile::tempdir().unwrap();
    let tasks = tasks(dir.path());
    for _ in 0..16 {
        start(&tasks, dir.path(), "sleep 100").await;
    }
    let more = tasks.start("x", Path::new("bash"), Vec::new(), dir.path()).await;
    assert!(more.unwrap_err().contains("stop one first"));
    let all = tasks.list();
    let stops = all.iter().map(|t| tasks.stop(&t.id));
    for stop in stops {
        stop.await.unwrap();
    }
}
