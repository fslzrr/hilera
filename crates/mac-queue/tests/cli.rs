//! These tests start the real binary.

use std::process::Command;

#[test]
fn refuses_a_job_and_shows_the_paths() {
    let out = Command::new(env!("CARGO_BIN_EXE_mac-queue"))
        .args(["FER-1 test", "echo", "the job ran"])
        .env("MAC_QUEUE_DIR", "/nowhere/queue")
        .env_remove("MAC_QUEUE_LOG")
        .output()
        .expect("the binary starts");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "the job must not run");
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains("folder: /nowhere/queue\n"), "{message}");
    assert!(
        message.contains("log: /nowhere/queue/events.jsonl\n"),
        "{message}"
    );
}
