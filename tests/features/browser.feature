@pending
Feature: A session in the browser
  Alpha criterion 5: a session opens in Firefox and Chrome through the relay, with editing and
  language server features from a node (phase 9).

  Scenario: A node session opens in the browser
    Given a node hosts a session of the demo project
    When the session is opened in a browser through the relay
    Then the file tree and the open tabs are shown
    And typed text reaches the file on the node

  Scenario: Diagnostics from the node's language server show in the browser
    Given the node's language server reports an error in the open file
    When the session is opened in a browser through the relay
    Then the problems panel lists the error with its line
