Feature: Editing basics
  A file opens from the tree in a tab, typing marks it unsaved and saving writes it.
  Alpha criterion 1: the repository is edited in Taco without falling back to another editor.

  Background:
    Given the demo project is open

  @headless @windows @android
  Scenario: The shell is in the accessibility tree
    Then the region "Explorer" is shown
    And the region "Editor" is shown
    And the tree "Project files" is shown
    And the toolbar "Application bar" is shown
    And the status "Status" is shown
    And the button "Explorer" is toggled on
    And the button "Terminal" is toggled off
    And the tree item "src" is shown
    And the tree item "README.md" is shown

  @headless @windows @android
  Scenario: Build output is left out of the file tree
    Then the tree item "src" is shown
    And the tree item "target" is not shown

  @headless @windows @android
  Scenario: A file opens from the tree in a tab with an editor
    When I open "src/main.rs" from the file tree
    Then the tab "main.rs" is shown
    And the tab panel "main.rs" is shown
    And the multiline text input "src/main.rs" is focused
    And the multiline text input "src/main.rs" has the value "fn main() {"

  @headless @windows @android
  Scenario: A second file opens in a second tab and Ctrl+PageUp goes back
    When I open "src/main.rs" from the file tree
    And I open "README.md" from the file tree
    Then there are 2 nodes with the role "tab"
    When I press "ctrl-pageup"
    Then the tab "main.rs" is selected

  @headless @windows @android
  Scenario: Typing marks the buffer unsaved
    When I open "README.md" from the file tree
    And I type "Hi "
    Then the status line contains "1 unsaved"
    And the multiline text input "README.md" has the value "Hi # Demo"

  @headless @windows @android @files
  Scenario: Saving writes the file and clears the unsaved mark
    When I open "README.md" from the file tree
    And I type "Hi "
    Then the project file "README.md" equals "# Demo\n\nA small project.\n"
    When I press "ctrl-s"
    Then the project file "README.md" equals "Hi # Demo\n\nA small project.\n"
    And the status line does not contain "unsaved"

  @headless @windows @android
  Scenario: Closing a tab with unsaved changes asks twice
    When I open "README.md" from the file tree
    And I type "x"
    And I press "ctrl-w"
    Then there are 1 nodes with the role "tab"
    And the status line contains "unsaved changes"
    When I press "ctrl-w"
    Then there are 0 nodes with the role "tab"

  @headless @windows @android
  Scenario: Folding a block hides its lines
    When I open "src/main.rs" from the file tree
    And I press "ctrl-shift-["
    Then the multiline text input "src/main.rs" has the value "fn main() {"
    And the status line contains "Rust"
    When I press "down"
    Then the multiline text input "src/main.rs" has the value "}"
