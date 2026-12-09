@headless @multi-device @agents
Feature: Agent permission requests
  Alpha criterion 4: a coding agent works on its own branch on a node while every editor window
  is closed; its permission requests arrive on the tablet and its changes are reviewed in the
  diff view. The node of the desktop is a real node of this process (iroh on loopback) that hosts
  the scripted ACP agent of taco-agents in a git worktree on a branch agent/<name>; the tablet is a
  second node of the group with an application instance. Every request and every signed decision
  travels over the service taco/agents/1.

  Scenario: A permission request reaches the tablet
    Given an agent runs on a node on the branch "agent/example"
    And no editor window is open on the desktop
    When the agent asks for permission to run a command
    Then the tablet shows the request in the approval inbox
    And approving it from the tablet lets the agent continue

  Scenario: An edit waits for approval and lands in the agent's worktree only
    Given an agent runs on a node on the branch "agent/example"
    When the agent asks for permission to edit "src/answer.rs"
    Then the tablet shows the request with the proposed edit of "src/answer.rs"
    And the file "src/answer.rs" does not exist in the agent's worktree yet
    When the user allows it once on the tablet
    Then the file "src/answer.rs" is in the agent's worktree
    And the repository's working branch does not have "src/answer.rs"

  Scenario: A device outside the group cannot approve
    Given an agent runs on a node on the branch "agent/example"
    When the agent asks for permission to edit "src/outside.rs"
    And a device outside the group signs an approval for it
    Then the node refuses it and the request still waits
    And the file "src/outside.rs" does not exist in the agent's worktree yet

  Scenario: The agent's changes are accepted in the diff view
    Given an agent runs on a node on the branch "agent/example"
    And the agent has changed two files on its branch
    When the user opens the review on the tablet
    Then the diff view lists the two files as changes
    And accepting a change merges it into the working branch

  Scenario: An agent started from the panel is placed by bidding
    Given the nodes of the group are up and the tablet shows the agents panel
    When I focus the text input "Prompt"
    And I type "say hello"
    And I click the button "Start session"
    Then the button "Session: say hello (agent/say-hello) on desktop" is shown
    And the status line contains "started say hello on desktop"
    When I click the button "Agent sessions"
    Then a list box option containing "say hello (agent/say-hello) on desktop" is shown

  Scenario: A finished session can be deleted from the tablet across the group
    Given an agent runs on a node on the branch "agent/example"
    And the tablet shows the agents panel
    When I click the button "Session actions"
    And I click the menu item "Delete session..."
    Then the dialog "Delete session" is shown
    When I click the button "Delete session"
    Then the agent "example" is gone from the node and its worktree is removed
