//! A local `Date` built from fields must use the time zone offset in force at
//! the resulting instant (ECMA-262 `UTC(t)`), also on DST change days.
//!
//! The C library reads `TZ` once per process, so every case runs in its own
//! child process with its zone set. Cross targets run under a user-mode
//! emulator (`CARGO_TARGET_<triple>_RUNNER`) that only wraps the top-level
//! test binary; a re-executed child cannot start there, so those cases are
//! skipped instead of failed.
#![cfg(unix)]

use rquickjs_core::{Context, Runtime};
use std::{env, process::Command};

const CHILD_ENV: &str = "QUICKJS_LOCAL_DATE_CASE";
const TEST_NAME: &str = "local_date_fields_use_offset_at_result";
const CHILD_STARTED: &str = "local-date-child-started";

const CASES: &[(&str, &str, &str)] = &[
    // DST ended 2026-04-05 03:00 local: midnight is still in daylight time.
    ("Australia/Sydney", "new Date(2026, 3, 5).getHours()", "0"),
    ("Australia/Sydney", "new Date(2026, 3, 5).getTime()", "1775307600000"),
    // 30-minute DST: back on 04-05 02:00, forward on 10-04 02:00.
    ("Australia/Lord_Howe", "new Date(2026, 3, 5).getTime()", "1775307600000"),
    ("Australia/Lord_Howe", "new Date(2026, 9, 4).getTime()", "1791034200000"),
    // A repeated time takes the earlier (daylight) instant.
    ("Australia/Sydney", "new Date(2026, 3, 5, 2, 30).getTime()", "1775316600000"),
    ("Europe/London", "new Date(2026, 9, 25, 1, 30).getTime()", "1792888200000"),
    // A skipped time uses the offset before the gap.
    ("Australia/Sydney", "new Date(2026, 9, 4, 2, 30).getHours()", "3"),
    ("Europe/London", "new Date(2026, 2, 29, 1, 30).getHours()", "2"),
    // Change at midnight: 00:00 does not exist, the day starts at 01:00.
    ("America/Santiago", "new Date(2026, 8, 6).getHours()", "1"),
    ("America/Santiago", "new Date(2026, 8, 6).getDate()", "6"),
    // Ordinary days and the setters, which share the path.
    ("Australia/Sydney", "new Date(2026, 0, 15, 12).getHours()", "12"),
    (
        "Australia/Sydney",
        "(() => { const d = new Date(2026, 3, 4, 12); d.setDate(5); d.setHours(0); return d.getHours() })()",
        "0",
    ),
];

#[test]
fn local_date_fields_use_offset_at_result() {
    if let Ok(index) = env::var(CHILD_ENV) {
        println!("{CHILD_STARTED}");
        let (zone, source, expected) = CASES[index.parse::<usize>().unwrap()];
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        let actual =
            context.with(|ctx| ctx.eval::<String, _>(format!("String({source})")).unwrap());
        assert_eq!(actual, expected, "TZ={zone} {source}");
        return;
    }

    let exe = env::current_exe().unwrap();
    let mut failures = Vec::new();
    let mut ran = 0;
    for (index, (zone, source, _)) in CASES.iter().enumerate() {
        let output = match Command::new(&exe)
            .args(["--exact", TEST_NAME, "--test-threads=1", "--nocapture"])
            .env(CHILD_ENV, index.to_string())
            .env("TZ", zone)
            .output()
        {
            Ok(output) => output,
            Err(err) => {
                eprintln!("skipped TZ={zone} {source}: cannot start child: {err}");
                continue;
            }
        };
        if !String::from_utf8_lossy(&output.stdout).contains(CHILD_STARTED) {
            eprintln!(
                "skipped TZ={zone} {source}: child did not start\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            continue;
        }
        ran += 1;
        if !output.status.success() {
            failures.push(format!(
                "TZ={zone} {source}\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    if ran == 0 {
        eprintln!("no case ran: this target cannot re-execute the test binary");
    }
}
