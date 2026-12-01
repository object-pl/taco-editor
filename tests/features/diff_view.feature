Feature: Diff view
  A diff opens as a tab, as a list of changes: one option per change, one list item per line
  named added, removed or unchanged. Each change has buttons that act on it. "Compare with
  saved" compares a buffer with its file, "Changes (git)" lists the files git reports and opens
  their diffs.
  Part of alpha criteria 1 and 4 (the same view reviews an agent's changes later).

  Background:
    Given the demo project is open

  @headless @windows @android
  Scenario: Compare with saved lists the change, and Revert puts the saved text back
    When I open "README.md" from the file tree
    And I type "Hi "
    And I press "ctrl-shift-p"
    And I type "Compare with saved"
    And I press "enter"
    Then the tab "README.md (saved)" is shown
    And the group "Diff: README.md (saved)" is shown
    And a list box option containing "Changed line 1" is shown
    And a list item containing "removed: # Demo" is shown
    And a list item containing "added: Hi # Demo" is shown
    And I take a screenshot "diff-unified"
    When I click the button "Revert hunk 1"
    Then the status line contains "Reverted change 1 in README.md"
    And the status "No differences" is shown
    When I click the tab "README.md"
    And I focus the multiline text input "README.md"
    And I press "ctrl-home"
    Then the multiline text input "README.md" has the value "# Demo"

  @headless @windows @android
  Scenario: F7 moves between changes and the side by side layout pairs the lines
    When I open "src/main.rs" from the file tree
    And I type "x"
    And I press "ctrl-end"
    And I type "// end"
    And I press "ctrl-shift-p"
    And I type "Compare with saved"
    And I press "enter"
    Then there are 2 nodes with the role "list box option"
    And the list box option "Changed line 1: xfn main() {" is selected
    When I press "f7"
    Then the list box option "Added line 4: // end" is selected
    When I click the button "Side by side"
    Then the button "Side by side" is toggled on
    And a list item containing "removed: fn main() {; added: xfn main() {" is shown
    And I take a screenshot "diff-side-by-side"

  @headless @windows @files
  Scenario: Changes from git list the modified files and a change can be staged
    Given everything in the project is committed to git
    When the file "src/main.rs" changes outside the editor to "fn main() {\n    println!(\"hello, world\");\n}\n"
    And I press "ctrl-shift-g"
    Then a list box option containing "modified: src/main.rs" is shown
    When I click a list box option containing "modified: src/main.rs"
    And I press "enter"
    Then the tab "main.rs (changes)" is shown
    And a list item containing "added:     println!(\"hello, world\");" is shown
    When I click the button "Stage hunk 1"
    Then the status line contains "Staged change 1 in src/main.rs"
    And the status "No differences" is shown
