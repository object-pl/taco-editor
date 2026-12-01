@browser
Feature: A session in the browser
  Alpha criterion 5: a session opens in Firefox and Chrome through the relay, with editing and
  language server features from a node (phase 9).

  Both scenarios run with TACO_DRIVER=browser: the web build in a headless browser, a node that
  hosts the demo project, and a relay of their own on loopback (docs/testing.md, "The browser").
  The second one needs rust-analyzer on the machine, because the node starts it.

  Scenario: A node session opens in the browser
    Given a node hosts a session of the demo project
    When the session is opened in a browser through the relay
    Then the tree item "README.md" is shown
    When I open "src/main.rs" from the file tree
    Then the tab "main.rs" is shown
    When I press "ctrl-a"
    And I type "// typed in the browser"
    And I press "ctrl-s"
    Then the project file "src/main.rs" equals "// typed in the browser"

  Scenario: Diagnostics from the node's language server show in the browser
    Given a node hosts a session of the demo project
    And the file "src/main.rs" changes outside the editor to "fn main() {\n    let count: u32 = \"three\";\n    println!(\"{count}\");\n}\n"
    When the session is opened in a browser through the relay
    And I open "src/main.rs" from the file tree
    And I click the button "Problems"
    Then a list box option containing "mismatched types" is shown
    And a list box option containing "src/main.rs line 3" is shown
