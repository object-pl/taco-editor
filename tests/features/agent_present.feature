@headless @multi-device @agents
Feature: Agent presentation on the tablet
  An agent running on a desktop node calls its per-session presentation MCP tools to open a file,
  highlight lines of code, and mark a panel on the tablet over the versioned taco/agents/1 sync.

  Scenario: An agent highlights lines and marks a panel on the tablet
    Given an agent runs on a node on the branch "agent/presenter"
    And the tablet shows the agents panel
    When the agent opens "src/main.rs" at line 2 on the tablet
    And the agent highlights lines 1 to 2 of "src/main.rs" with label "Check entry point"
    And the agent marks the panel "Explorer" with label "Project files"
    Then the tablet shows the highlight note "Check entry point" by "presenter"
    And the tablet shows the mark note "Project files" by "presenter" on "Explorer"
    When the user dismisses the marks on the tablet
    Then the tablet shows no presentation notes by "presenter"
