Feature: Editor tab context menu and pinned tabs
  Editor tabs offer a context menu to pin, close in bulk, copy paths, reveal in Explorer, and split.

  Background:
    Given the demo project is open

  @headless @windows @android
  Scenario: Opening the tab context menu pins a tab and keeps it open during Close others
    When I open "Cargo.toml" from the file tree
    And I open "README.md" from the file tree
    And I open "src/main.rs" from the file tree
    Then there are 3 nodes with the role "tab"
    When I focus the tab list "Open files"
    And I press "shift-f10"
    Then the menu "Tab actions" is shown
    And the menu item "Close" is shown
    And the menu item "Close others" is shown
    And the menu item "Close to the right" is shown
    And the menu item "Close saved" is shown
    And the menu item "Close all" is shown
    And the menu item "Pin tab" is shown
    And the menu item "Copy path" is shown
    And the menu item "Copy relative path" is shown
    And the menu item "Reveal in Explorer" is shown
    And the menu item "Split right" is shown
    When I click the menu item "Pin tab"
    Then the button "Unpin main.rs" is shown
    And the button "Close main.rs" is not shown
    And the first tab starts with "main.rs"
    When I click the tab "README.md"
    And I focus the tab list "Open files"
    And I press "shift-f10"
    And I click the menu item "Close others"
    Then there are 2 nodes with the role "tab"
    And the tab "main.rs" is shown
    And the tab "README.md" is shown
    And the tab "Cargo.toml" is not shown
