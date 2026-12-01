Feature: Screen readers
  Alpha criterion 6: NVDA on Windows and TalkBack on the tablet can open a file, move through
  it, read diagnostics and accept a completion. These scenarios assert everything a screen
  reader relies on for those four actions, through the accessibility tree of the application: a
  text area is a run of text per line with the caret as a selection over them, a move by
  character, word or line is the one the Windows and Android adapters compute from that tree
  (`taco_automation::reader`), a diagnostic at the caret is in the description and in a live
  region, a completion is a list box whose active option is the focus and can be clicked by the
  accessibility action. On a device the same scenarios run through the endpoint, and the
  platform's own accessibility layer is checked by the scripts of docs/accessibility.md. The
  last scenario is the listening check that only a person can do.
  The scripted server of taco-fake-lsp reports the word FIXME as an error and offers println!,
  print!, format! and more after a plain word.

  Background:
    Given the demo project is open with the fake language server

  @headless @windows @android
  Scenario: Opening a file gives a named text area with one run of text per line
    When I open "src/main.rs" from the file tree
    Then the tab "main.rs" is selected
    And the multiline text input "src/main.rs" is focused
    And the multiline text input "src/main.rs" has 4 text runs
    And the multiline text input "src/main.rs" has the text "fn main() {\n    println!(\"hello\");\n}\n"
    And the multiline text input "src/main.rs" has the value "fn main() {"
    And the multiline text input "src/main.rs" has the description "Line 1 of 4, column 1."
    And the multiline text input "src/main.rs" offers the action "set_text_selection"
    And the selection of the multiline text input "src/main.rs" is 0 to 0

  @headless @windows @android
  Scenario: The caret keys keep the selection and the description in step
    When I open "src/main.rs" from the file tree
    And I press "down"
    And I press "end"
    Then the multiline text input "src/main.rs" has the value "    println!(\"hello\");"
    And the caret of the multiline text input "src/main.rs" is at column 22
    And the multiline text input "src/main.rs" has the description "Line 2 of 4, column 23."
    When I press "shift-up"
    Then the multiline text input "src/main.rs" has a description containing "characters selected."

  @headless @windows @android
  Scenario: The screen reader moves through the text by line
    When I open "src/main.rs" from the file tree
    And the screen reader moves to the next line
    Then the screen reader says "fn main() {"
    And the multiline text input "src/main.rs" has the value "    println!(\"hello\");"
    When the screen reader moves to the next line
    Then the screen reader says "    println!(\"hello\");"
    And the multiline text input "src/main.rs" has the value "}"
    When the screen reader moves to the previous line
    Then the screen reader says "    println!(\"hello\");"

  @headless @windows @android
  Scenario: The screen reader moves through a line by word
    When I open "src/main.rs" from the file tree
    And I press "down"
    And the screen reader moves to the next word
    Then the screen reader says "    "
    When the screen reader moves to the next word
    Then the screen reader says "println"
    When the screen reader moves to the next word
    Then the screen reader says "!(\""
    When the screen reader moves to the next word
    Then the screen reader says "hello"
    And the caret of the multiline text input "src/main.rs" is at column 19
    When the screen reader moves to the previous word
    Then the screen reader says "hello"

  @headless @windows @android
  Scenario: The screen reader moves by character and stops at both ends
    When I open "src/main.rs" from the file tree
    Then the screen reader cannot move to the previous character
    When the screen reader moves to the next character
    Then the screen reader says "f"
    When the screen reader moves to the next character
    Then the screen reader says "n"
    When the screen reader moves to the previous character
    Then the screen reader says "n"
    When I press "ctrl-end"
    Then the screen reader cannot move to the next line

  @headless @windows @android
  Scenario: The screen reader extends the selection by word
    When I open "src/main.rs" from the file tree
    And the screen reader selects the next word
    Then the screen reader says "fn "
    And the selection of the multiline text input "src/main.rs" is 0 to 3
    And the multiline text input "src/main.rs" has a description containing "3 characters selected."

  @headless @windows @android
  Scenario: A diagnostic is read when the caret arrives on it
    When I open "src/lib.rs" from the file tree
    And I press "ctrl-end"
    And I type "// FIXME now"
    And I press "ctrl-shift-m"
    Then a list box option containing "error: FIXME must be fixed before release" is shown
    When I press "escape"
    And I press "home"
    And I press "right"
    And I press "right"
    And I press "right"
    Then the multiline text input "src/lib.rs" has a description containing "error: FIXME must be fixed before release"
    And the live region "Announcements" contains "error: FIXME must be fixed before release"

  @headless @windows @android
  Scenario: A completion is a list box the reader can accept with Enter
    When I open "src/lib.rs" from the file tree
    And I press "ctrl-end"
    And I type "pri"
    Then the list box "Completions" is shown
    And the list box option "println!, macro" is selected
    And a list box option containing "println!" offers the action "click"
    And the multiline text input "src/lib.rs" is focused
    When I press "enter"
    Then the list box "Completions" is not shown
    And the multiline text input "src/lib.rs" has the value "println!(\"text\")"

  @headless @windows @android
  Scenario: A completion is accepted by the click action, which is a double tap in TalkBack
    When I open "src/lib.rs" from the file tree
    And I press "ctrl-end"
    And I type "pri"
    Then the list box "Completions" is shown
    When the screen reader activates the list box option containing "print!"
    Then the list box "Completions" is not shown
    And the multiline text input "src/lib.rs" has the value "print!(\"text\")"

  @headless @windows @android
  Scenario: Moving the caret is not announced and a message is
    When I open "src/main.rs" from the file tree
    And I note the live regions
    And I press "down"
    And I press "end"
    Then no live region has changed since I noted them
    And the status line contains "Ln 2, Col 23"
    When I type "x"
    And I press "ctrl-s"
    Then the live region "Announcements" contains "Saved src/main.rs"

  @headless @windows @android
  Scenario: Every control has a name and a palette is a modal dialog
    When I open "src/main.rs" from the file tree
    Then every node that can be operated has a name
    When I press "ctrl-shift-p"
    Then the dialog "Command palette" is modal
    And every node that can be operated has a name
    When I press "escape"
    Then the multiline text input "src/main.rs" is focused

  @manual
  Scenario: Listening check with NVDA on Windows and TalkBack on the tablet
    Given NVDA runs on the desktop and TalkBack on the tablet, each with the editor open on a Rust file
    When the user follows the steps of docs/accessibility.md on each
    Then both open a file, move through it by line and word, hear an error at the caret and accept a completion
