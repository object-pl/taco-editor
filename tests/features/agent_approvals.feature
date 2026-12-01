@pending @multi-device
Feature: Agent permission requests
  Alpha criterion 4: a coding agent works on its own branch on a node while every editor window
  is closed; its permission requests arrive on the tablet and its changes are reviewed in the
  diff view. Needs the agents panel and the diff view (phase 8).

  Scenario: A permission request reaches the tablet
    Given an agent runs on a node on the branch "agent/example"
    And no editor window is open on the desktop
    When the agent asks for permission to run a command
    Then the tablet shows the request in the approval inbox
    And approving it from the tablet lets the agent continue

  Scenario: The agent's changes are accepted in the diff view
    Given the agent has changed two files on its branch
    When the user opens the review on the tablet
    Then the diff view lists the two files as changes
    And accepting a change merges it into the working branch
