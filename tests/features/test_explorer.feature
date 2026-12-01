@headless @unix @files
Feature: Test explorer
  Roadmap phase 4b: the tests of the user's own project, run from Taco. The project here is a
  small crate with Rust tests and a feature file, and a stand-in for a cucumber runner that prints
  what the basic writer prints. The application has no group, so its tasks run in the project
  folder. A test records its own runs in runs.log.

  Scenario: The tests and scenarios of the project are listed before anything runs
    Given a project with Rust tests and a feature file is open
    When I press "ctrl-alt-t"
    Then the tree "Tests" is shown
    And the status "Test summary" has a value containing "0 passed"
    And a tree item containing "Open the palette" is shown
    When I focus the text input "Filter tests"
    And I type "adds_again"
    Then a tree item containing "adds_again" is shown

  Scenario: Run all lists the failures with their durations and source links
    Given a project with Rust tests and a feature file is open
    When I press "ctrl-alt-t"
    And I click the button "Run all"
    Then within 120 seconds the status "Task status" has a value containing "features: exit code 1"
    And the status "Test summary" has a value containing "2 failed"
    And a tree item containing "FAILED  Show the broken thing" is shown
    When I focus the text input "Filter tests"
    And I type "failed"
    Then a tree item containing "FAILED  fails_on_purpose" is shown
    When I click a tree item containing "fails_on_purpose"
    Then the tab "lib.rs" is shown
    And the status line contains "Ln 33,"
    And the group "Test details" has a value containing "failed at src/lib.rs:33"

  Scenario: Rerun failed runs only the tests that failed
    Given a project with Rust tests and a feature file is open
    When I press "ctrl-alt-t"
    And I click the button "Run all"
    Then within 120 seconds the status "Task status" has a value containing "features: exit code 1"
    When I click the button "Rerun failed"
    Then within 120 seconds the status "Task status" has a value containing "tests: exit code 101"
    And within 120 seconds the status "Task status" has a value containing "features: exit code 1"
    And the project file "runs.log" lists "adds" 1 time
    And the project file "runs.log" lists "adds_again" 1 time
    And the project file "runs.log" lists "fails_on_purpose" 2 times

  Scenario: One scenario runs on its own
    Given a project with Rust tests and a feature file is open
    When I press "ctrl-alt-t"
    And I click a tree item containing "Show the broken thing"
    And I click the button "Run selected"
    Then within 120 seconds the status "Task status" has a value containing "features: exit code 1"
    And a tree item containing "FAILED  Show the broken thing" is shown
    And a tree item containing "not run  Open the palette" is shown

  Scenario: A step opens its step definition
    Given a project with Rust tests and a feature file is open
    When I press "ctrl-alt-t"
    And I click a tree item containing "Open the palette"
    And I click a tree item containing "When I press the shortcut"
    Then the tab "steps.rs" is shown
    And the status line contains "Ln 4,"

  Scenario: A JUnit file is imported as results
    Given a project with Rust tests and a feature file is open
    And the file "reports/junit.xml" changes outside the editor to "<testsuite name=\"ext\"><testcase classname=\"ext.Suite\" name=\"works\" time=\"0.5\"/><testcase classname=\"ext.Suite\" name=\"breaks\" time=\"0.2\"><failure message=\"nope\"/></testcase></testsuite>"
    When I press "ctrl-alt-t"
    And I focus the text input "JUnit XML file"
    And I type "reports/junit.xml"
    And I press "enter"
    And I focus the text input "Filter tests"
    And I type "ext"
    Then within 10 seconds a tree item containing "FAILED  breaks" is shown
    And a tree item containing "passed  works" is shown
