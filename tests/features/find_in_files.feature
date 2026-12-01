Feature: Find in files
  The search panel lists hits with file and line, leaves out build output and opens a hit at
  its line.

  Background:
    Given the demo project is open

  @headless @windows @android
  Scenario: A search lists the hit and opens it at its line
    When I press "ctrl-shift-f"
    Then the region "Search" is shown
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
