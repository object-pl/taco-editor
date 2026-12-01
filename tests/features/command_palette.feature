Feature: Command palette and go to file
  Every action is reachable from the keyboard: the palette lists all commands, and go to file
  ranks the files of the project.

  Background:
    Given the demo project is open

  @headless @windows @android
  Scenario: The palette filters commands and runs the first one
    When I press "ctrl-shift-p"
    Then the dialog "Command palette" is shown
    And the text input "Command palette" is focused
    When I type "toggle term"
    Then the first list box option starts with "View: Toggle terminal"
    When I press "enter"
    Then the dialog "Command palette" is not shown
    And the button "Terminal" is toggled on

  @headless @windows @android
  Scenario: Go to file ranks by name and opens the choice
    When I press "ctrl-p"
    And I type "mod"
    Then the dialog "Go to file" is shown
    And the first list box option starts with "mod.rs"
    When I press "enter"
    Then the tab "mod.rs" is shown
    And the multiline text input "src/util/mod.rs" is shown

  @headless @windows @android
  Scenario: Escape closes the palette without running anything
    When I press "ctrl-shift-p"
    And I type "toggle term"
    And I press "escape"
    Then the dialog "Command palette" is not shown
    And the button "Terminal" is toggled off
