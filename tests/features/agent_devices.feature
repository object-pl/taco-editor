@android @windows @agents-device
Feature: Agents on a node, seen from a device
  Alpha criterion 4 on real devices. The scenario needs a node that hosts a real agent and a
  request that waits: scripts/agents-devices.sh starts both, then runs this feature against the
  tablet (`TACO_PLATFORM=android`) or the Windows VM (`TACO_PLATFORM=windows`) through the
  automation endpoint. The device is a member of the node's group and reaches the node over the
  home network. Nothing here runs in CI: no headless tag.

  Background:
    Given the demo project is open

  Scenario: The device answers the request of an agent that works on a node and accepts its change
    When I press "ctrl-shift-a"
    Then a group containing "Approval request" is shown
    And the status line contains "Agents: 1 request to answer"
    When I take a screenshot "agents-1-request-arrives"
    And I click the button "Show diff"
    Then a region containing "Proposed edit of" is shown
    When I take a screenshot "agents-2-proposed-edit"
    And I click the button "Close proposal"
    And I click the button "Allow once"
    And I click the button "Agent sessions"
    Then a list box option containing ", done, 1 changed files" is shown
    When I take a screenshot "agents-3-agent-idle"
    And I click the button "Review changes"
    Then a list box option containing "modified: src/lib.rs" is shown
    And a group containing "Diff: src/lib.rs" is shown
    When I take a screenshot "agents-4-review-in-the-diff-view"
    And I click the button "Accept changes"
    And I click the button "Confirm merge into main"
    Then the status line contains "accepted: merged agent/"
    When I take a screenshot "agents-5-accepted"
