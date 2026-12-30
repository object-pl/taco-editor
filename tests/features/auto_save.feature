@files
Feature: Auto save
  A modified file is written about a second after the last edit, with no Ctrl+S, and a file
  that changed on disk while the buffer had edits is never written over without a decision.

  Background:
    Given the demo project is open with auto save on

  @headless @windows
  Scenario: A file is saved a second after typing stops
    When I open "README.md" from the file tree
    And I type "Hi "
    Then the project file "README.md" equals "Hi # Demo\n\nA small project.\n"
    And the status line does not contain "unsaved"

  @headless @windows
  Scenario: A buffer in conflict is not written by auto save
    When I open "README.md" from the file tree
    And I type "mine "
    And the file "README.md" changes outside the editor to "# Theirs\n"
    Then the tab "README.md (changed on disk)" is shown
    When I wait 3 seconds
    Then the project file "README.md" equals "# Theirs\n"
    And the tab "README.md (changed on disk)" is shown
    And the multiline text input "README.md" has the value "mine # Demo"

  @headless @windows
  Scenario: Typing on after a save does not turn the save into a conflict
    When I open "README.md" from the file tree
    And I type "one "
    Then the project file "README.md" equals "one # Demo\n\nA small project.\n"
    When I type "two "
    Then the project file "README.md" equals "one two # Demo\n\nA small project.\n"
    And the tab "README.md" is shown
    And the status line does not contain "unsaved"
