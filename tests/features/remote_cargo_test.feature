@pending
Feature: cargo test on a node
  Alpha criterion 3: from the tablet, cargo test runs on the desktop or the Linux server with
  the output streamed back, Ctrl+C working and failed tests listed. Needs the test explorer
  (ROADMAP phase 4b) and a node.

  Scenario: Tests run on a node and the output streams back
    Given a node with a Rust toolchain is in the group
    When the tablet runs "cargo test" for the open project
    Then the output appears line by line while the tests run
    And the place of execution is shown with the task

  Scenario: Ctrl+C stops the run and failed tests are listed
    Given a test run is in progress on a node
    When the user presses Ctrl+C in the terminal of the task
    Then the run ends and the exit state says it was interrupted
    And every test that failed before is listed with its location
