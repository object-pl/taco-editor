@android @windows @agents-device-kilo
Feature: Kilo CLI on a node, seen from a device
  Alpha criterion 4 with the second agent, Kilo CLI (`kilo acp`) on a local OpenAI-compatible model, as
  `agent_devices.feature` has it for Claude Code. The scenario needs a node that hosts Kilo and a request that
  waits: `scripts/agents-devices.sh` starts both, then `AGENT=kilo scripts/agents-devices.sh android` or `windows`
  runs this feature against the tablet or the Windows VM through the automation endpoint. The device is a
  member of the node's group and reaches the node over the home network. Nothing here runs in CI: the model
  is on a machine of the home network, and the feature has no headless tag.

  Background:
    Given the demo project is open

  Scenario: The device answers the request of an agent that works on a node and accepts its change
    When I press "ctrl-shift-a"
    Then a group containing "Approval request" is shown
    And the status line contains "Agents: 1 request to answer"
    When I take a screenshot "kilo-agents-1-request-arrives"
    And I click the button "Show diff"
    Then a region containing "Proposed edit of" is shown
    When I take a screenshot "kilo-agents-2-proposed-edit"
    And I click the button "Close proposal"
    And I click the button "Allow once"
    And I click the button "Agent sessions"
    Then a list box option containing ", done, 1 changed files" is shown
    When I take a screenshot "kilo-agents-3-agent-idle"
    And I click the button "Review changes"
    Then a list box option containing "modified: src/lib.rs" is shown
    And a group containing "Diff: src/lib.rs" is shown
    When I take a screenshot "kilo-agents-4-review-in-the-diff-view"
    And I click the button "Accept changes"
    And I click the button "Confirm merge into main"
    Then the status line contains "accepted: merged agent/"
    When I take a screenshot "kilo-agents-5-accepted"
