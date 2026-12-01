@pending
Feature: Screen readers
  Alpha criterion 6: NVDA on Windows and TalkBack on the tablet can open a file, move through
  it, read diagnostics and accept a completion. The accessibility tree is asserted by every
  other feature; this one is the manual and device check (phase 10), kept here so the criterion
  has a scenario.

  Scenario: NVDA opens a file and reads a line
    Given NVDA runs on the desktop with the editor window focused
    When the user opens a file from the tree and moves down one line
    Then NVDA announces the text of the line

  Scenario: TalkBack accepts a completion
    Given TalkBack runs on the tablet with a Rust file open
    When the user opens the completion list and chooses an entry
    Then TalkBack announces the entry and the text is inserted
