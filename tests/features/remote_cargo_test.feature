@headless @multi-device @unix
Feature: cargo test on a node
  Alpha criterion 3: from the tablet, cargo test runs on the desktop or the Linux server with
  the output streamed back, Ctrl+C working and failed tests listed. Two application instances
  with their own identity share a session remote; the desktop has a node that runs tasks, and the
  tablet's application reaches it only through the node it hosts itself, which runs nothing. The
  crate is on the tablet and not committed: the node runs the session's snapshot of it.

  Background:
    Given the desktop and the tablet belong to one group
    And a node with a Rust toolchain runs on the desktop and the tablet runs nothing itself

  Scenario: Tests run on a node and the output streams back
    Given the project is a crate with a passing test and a failing test
    When the tablet runs the task "cargo test"
    Then within 90 seconds the terminal "Task output" has a value containing "Compiling"
    And the status "Task status" has a value containing "running on desktop"
    And within 120 seconds the status "Task status" has a value containing "exit code 101"
    And the status "Task status" has a value containing "on desktop"
    And the group "Why here" has a value containing "tablet"

  Scenario: Ctrl+C stops the run and failed tests are listed
    Given the project is a crate with a passing test, a failing test and a test that waits for Ctrl+C
    And a test run is in progress on a node
    When the user presses Ctrl+C in the terminal of the task
    Then within 30 seconds the status "Task status" has a value containing "stopped (interrupted)"
    When I click a button containing "Tests"
    Then within 10 seconds a tree item containing "FAILED  fails_on_purpose" is shown
    And a tree item containing "passed  adds" is shown
    When I click a tree item containing "fails_on_purpose"
    Then the group "Test details" has a value containing "failed at src/lib.rs:33"
    And the status line contains "Ln 33,"
