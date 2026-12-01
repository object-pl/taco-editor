Feature: Completion
  Typing opens a list of completions at the caret, narrowed by every letter. Up, Down, Enter,
  Tab and Escape work in it while the keyboard focus stays in the text, so a soft keyboard keeps
  working. The list is a list box and the text area names the selected option. The server is the
  scripted one of taco-fake-lsp: after a plain word it offers println!, print!, format!,
  String::new, answer and main.
  Part of alpha criteria 1 and 6.

  Background:
    Given the demo project is open with the fake language server
    When I open "src/lib.rs" from the file tree
    And I press "ctrl-end"

  @headless @windows @android
  Scenario: Typing opens a list that narrows with every letter
    When I type "pri"
    Then the list box "Completions" is shown
    And a list box option containing "print!" is shown
    And the list box option "println!, macro" is selected
    And the multiline text input "src/lib.rs" is focused
    And I take a screenshot "completion-list"
    When I type "ntl"
    Then there is 1 node with the role "list box option"

  @headless @windows @android
  Scenario: Enter inserts a snippet with its placeholder selected
    When I type "printl"
    And I press "enter"
    Then the list box "Completions" is not shown
    And the multiline text input "src/lib.rs" has the value "println!(\"text\")"
    When I type "hello"
    Then the multiline text input "src/lib.rs" has the value "println!(\"hello\")"

  @headless @windows @android
  Scenario: Escape closes the list and inserts nothing
    When I type "ma"
    Then the list box "Completions" is shown
    When I press "escape"
    Then the list box "Completions" is not shown
    And the multiline text input "src/lib.rs" has the value "ma"

  @headless @windows @android
  Scenario: Tab inserts the completion and its additional edit
    When I type "ans"
    And I press "tab"
    Then the multiline text input "src/lib.rs" has the value "answer"
    When I press "ctrl-home"
    Then the multiline text input "src/lib.rs" has the value "use crate::util::answer;"

  @headless @windows @android
  Scenario: Ctrl+Space asks without typing and a click on an option inserts it
    When I press "ctrl-space"
    Then the list box "Completions" is shown
    And there are 6 nodes with the role "list box option"
    When I click the list box option "String::new, fn new() -> String"
    Then the multiline text input "src/lib.rs" has the value "String::new"
    And the multiline text input "src/lib.rs" is focused
    And the list box "Completions" is not shown
