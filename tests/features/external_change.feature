@files
Feature: External changes to open files
  Alpha criterion 7 in its smallest form: work in a buffer is never overwritten by a change on
  disk without a decision. A clean buffer follows the disk, a modified one reports a conflict.

  Background:
    Given the demo project is open

  @headless @windows
  Scenario: A buffer without changes reloads when the file changes on disk
    When I open "README.md" from the file tree
    Then the multiline text input "README.md" has the value "# Demo"
    When the file "README.md" changes outside the editor to "# Changed outside\n"
    Then the multiline text input "README.md" has the value "# Changed outside"
    And the tab "README.md" is shown

  @headless @windows
  Scenario: A modified buffer reports a conflict and keeps its text
    When I open "README.md" from the file tree
    And I type "mine "
    And the file "README.md" changes outside the editor to "# Theirs\n"
    Then the tab "README.md (changed on disk)" is shown
    And the multiline text input "README.md" has the value "mine # Demo"
    And the project file "README.md" equals "# Theirs\n"

  @headless @windows
  Scenario: The first save of a conflicted buffer is refused and the second overwrites
    When I open "README.md" from the file tree
    And I type "mine "
    And the file "README.md" changes outside the editor to "# Theirs\n"
    Then the tab "README.md (changed on disk)" is shown
    When I press "ctrl-s"
    Then the status line contains "save again"
    And the project file "README.md" equals "# Theirs\n"
    When I press "ctrl-s"
    Then the project file "README.md" equals "mine # Demo\n\nA small project.\n"
    And the tab "README.md" is shown

  @headless @windows
  Scenario: Reload from disk takes the disk text and clears the conflict
    When I open "README.md" from the file tree
    And I type "mine "
    And the file "README.md" changes outside the editor to "# Theirs\n"
    Then the tab "README.md (changed on disk)" is shown
    When I press "ctrl-shift-p"
    And I type "reload from"
    And I press "enter"
    Then the multiline text input "README.md" has the value "# Theirs"
    And the tab "README.md" is shown

  @headless @windows
  Scenario: Files created and removed outside show up in the tree
    Then the tree item "notes.md" is not shown
    When the file "notes.md" changes outside the editor to "# Notes\n"
    Then the tree item "notes.md" is shown
    When the file "notes.md" is removed outside the editor
    Then the tree item "notes.md" is not shown
