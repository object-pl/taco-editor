Feature: Problems in the text
  A diagnostic the server publishes is underlined in the text, listed in the problems panel and
  reachable with F8 and Shift+F8. The scripted server of taco-fake-lsp reports the word TODO as
  a warning and the word FIXME as an error. The underline itself is checked in the screenshots
  of the device runs; here the list, the keys and the hover are asserted.
  Part of alpha criteria 1 and 6.

  Background:
    Given the demo project is open with the fake language server
    When I open "src/lib.rs" from the file tree
    And I press "ctrl-end"

  @headless @windows @android
  Scenario: A warning reaches the problems panel and F8 goes to it
    When I type "// TODO later"
    And I press "ctrl-shift-m"
    Then a list box option containing "warning: unfinished work: TODO" is shown
    When I press "ctrl-home"
    And I press "f8"
    Then the status line contains "Problem 1 of 1, warning: unfinished work: TODO"

  @headless @windows @android
  Scenario: Hovering a problem shows its message
    When I type "// FIXME now"
    And I press "ctrl-shift-m"
    Then a list box option containing "error: FIXME must be fixed before release" is shown
    And I take a screenshot "diagnostics-underlined"
    # Opening the panel moved the focus into it; Escape gives it back to the text.
    When I press "escape"
    When I press "left"
    And I press "left"
    And I press "left"
    And I press "left"
    And I press "left"
    And I press "left"
    And I press "ctrl-k"
    And I press "ctrl-i"
    Then a tooltip containing "error: FIXME must be fixed before release" is shown
