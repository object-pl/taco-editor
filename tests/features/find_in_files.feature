Feature: Find in files
  The find-in-files field at the bottom of the explorer lists hits with file and line in place of
  the tree, leaves out build output, opens a hit at its line and gives the tree back on Escape.

  Background:
    Given the demo project is open

  @headless @windows @android
  Scenario: A search lists the hit and opens it at its line
    When I press "ctrl-shift-f"
    Then the region "Explorer" is shown
    And the text input "Search in files" is focused
    When I press "ctrl-a"
    And I press "delete"
    And I type "hello"
    And I press "enter"
    Then there are 1 nodes with the role "list box option"
    And a list box option containing "src/main.rs, line 2" is shown
    When I click a list box option containing "src/main.rs, line 2"
    And I press "enter"
    Then the tab "main.rs" is shown
    And the multiline text input "src/main.rs" has the value "    println!(\"hello\");"

  @headless @windows @android
  Scenario: Escape ends the search and the tree comes back
    When I press "ctrl-shift-f"
    And I type "hello"
    And I press "enter"
    Then there are 1 nodes with the role "list box option"
    When I press "escape"
    Then there are 0 nodes with the role "list box option"
    And the region "Explorer" is shown
