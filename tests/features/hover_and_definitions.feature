Feature: Hover, definitions and references
  The caret is inside the word "answer" of src/lib.rs. Ctrl+K Ctrl+I shows what the server says
  as plain styled text, F12 goes to the definition and Alt+Left comes back, Shift+F12 lists the
  references in a panel. The server is the scripted one of taco-fake-lsp.
  Part of alpha criterion 1.

  Background:
    Given the demo project is open with the fake language server
    When I open "src/lib.rs" from the file tree
    And I press "ctrl-end"
    And I press "up"
    And I press "up"
    And I press "end"
    And I press "left"
    And I press "left"
    And I press "left"

  @headless @windows @android
  Scenario: The hover command shows the server's markdown as text
    When I press "ctrl-k"
    And I press "ctrl-i"
    Then a tooltip containing "fn answer() -> u32" is shown
    And a tooltip containing "Returns the demo answer, see the docs and main." is shown
    And I take a screenshot "hover-card"

  @headless @windows @android
  Scenario: A key closes the hover card
    When I press "ctrl-k"
    And I press "ctrl-i"
    Then a tooltip containing "fn answer" is shown
    When I press "right"
    Then there are 0 nodes with the role "tooltip"

  @headless @windows @android
  Scenario: F12 opens the definition and Alt+Left goes back
    When I press "f12"
    Then the multiline text input "src/util/mod.rs" is focused
    And the tab "mod.rs" is shown
    And the multiline text input "src/util/mod.rs" has the value "pub fn answer() -> u32 {"
    When I press "alt-left"
    Then the multiline text input "src/lib.rs" is focused
    And the multiline text input "src/lib.rs" has the value "    util::answer()"

  @headless @windows @android
  Scenario: Shift+F12 lists the references and a row opens the place
    When I press "shift-f12"
    Then the list box "References" is shown
    And a list box option containing "src/lib.rs, line 4" is shown
    And a list box option containing "src/util/mod.rs, line 1" is shown
    And I take a screenshot "references-panel"
    When I click a list box option containing "src/util/mod.rs, line 1"
    And I press "enter"
    Then the multiline text input "src/util/mod.rs" is focused
