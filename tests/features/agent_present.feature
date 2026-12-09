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

  Scenario: An agent proposes a local web page and the user opens it in the Web panel
    Given an agent runs on a node on the branch "agent/presenter"
    And the tablet shows the agents panel
    When the agent proposes a local static page titled "Local spec" for "Check section 2"
    Then the tablet shows the web proposal card by "presenter" titled "Local spec"
    And the Web panel is not open on the tablet
    When the user opens the proposed web page on the tablet
    Then the tablet shows the local static page URL in the Web address bar
    When the user closes the web page on the tablet
    Then the Web panel is not open on the tablet

  Scenario: Presentation MCP calls bypass the ACP approvals inbox
    Given an agent runs on a node on the branch "agent/presenter"
    And the tablet shows the agents panel
    When the agent requests ACP permission for presentation tool "taco_open_file" with '{"path":"src/main.rs","line":2}'
    And the agent requests ACP permission for presentation tool "taco_ui_state" with '{}'
    Then the node approval inbox has no pending requests
    And the agent activity contains "present_perm taco_ui_state ok=true"

  Scenario: An agent controls the UI and edits a file with approval in chat and undo
    Given an agent runs on a node on the branch "agent/controller"
    And the tablet shows the agents panel
    When the agent calls MCP tool "taco_list_commands" with '{"query":"Set theme"}'
    Then the agent activity contains "theme.set"
    When the agent starts MCP tool "taco_run_command" with '{"id":"theme.set","args":{"theme":"light"}}'
    Then the tablet shows a UI approval card for "controller" containing "switch theme to light"
    When the user allows the UI action once on the tablet
    Then the agent finishes its MCP turn with "present taco_run_command ok=true"
    And the tablet shows a UI action line by "controller" containing "Switched theme to light"
    When the agent starts MCP tool "taco_edit_file" with '{"path":"README.md","edits":[{"old_text":"# Demo","new_text":"# Agent Demo"}]}'
    Then the tablet shows a UI approval card for "controller" containing "edit README.md"
    When the user allows the UI action for this session on the tablet
    Then the agent finishes its MCP turn with "present taco_edit_file ok=true"
    And the tablet editor "README.md" contains "# Agent Demo"
    When the user undoes in the tablet editor
    Then the tablet editor "README.md" contains "# Demo"
