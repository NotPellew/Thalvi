//! Frozen command traces scored by the same CLI as the published report.

use std::process::Command;

#[test]
fn replay_counts_early_actions_retractions_false_triggers_and_corrections() {
    let output = Command::new(env!("CARGO_BIN_EXE_thalvi-bench"))
        .args(["--replay", "tests/commands.json", "--quiet", "0.5"])
        .output()
        .expect("run benchmark");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).expect("report");
    for count in [
        "committed words were revised: 3 of 5",
        "taken-back object committed early: 2 of 3",
        "| first actionable | 5 | 4 | 3 | 1 | 1 | 0 |",
        "| last scripted | 5 | 4 | 3 | 1 | 1 | 0 |",
        "committed words were revised: 1 of 2",
        "| first actionable | 2 | 1 | 1 | 0 | 1 | 1 |",
    ] {
        assert!(report.contains(count), "missing {count} in {report}");
    }
}
