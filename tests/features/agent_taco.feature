@headless @multi-device @agents @agents-taco
Feature: Taco's own agent on a node
  The agent kind `taco` is the program `taco-agent`: it speaks ACP on stdio and drives a model through an
  OpenAI-compatible server. These scenarios are the ones of `agent_approvals.feature` with that agent in place
  of the scripted ACP agent. The model is a scripted server on a loopback port that answers from a list, so
  the scenarios run in CI. The node of the desktop hosts `taco-agent` in a git worktree on `agent/<name>`; the
  tablet is a second node of the group with an application instance. Every request and every signed decision
  travels over the service `taco/agents/1`. `agent_devices_taco.feature` is the same flow with the real model
  on a real device.

  Scenario: A session started from the panel gives the model the task and shows its answer
    Given the nodes of the group are up with a scripted model and the tablet shows the agents panel
    And the model will answer "The scripted model says hello."
    When I focus the text input "Prompt"
    And I type "Say hello to the team"
    And I click the button "Start session"
    Then the button "Session: Say hello to the team (agent/say-hello-to-the) on desktop" is shown
    And the status line contains "started Say hello to the team on desktop"
    When I click the button "Agent sessions"
    Then a list box option containing "Say hello to the team (agent/say-hello-to-the) on desktop" is shown
    And the agent "say-hello-to-the" has said "The scripted model says hello."
    And the model got the task "Say hello to the team"

  Scenario: A command the model asks for waits for approval on the tablet
    Given a Taco agent runs on a node on the branch "agent/example" with a scripted model
    And no editor window is open on the desktop
    And the model will run the command "git --version"
    And the model will answer "The command ran."
    When the agent is given the task "Check which git is installed"
    Then the tablet shows the request in the approval inbox
    And approving it from the tablet lets the agent continue
    And the model was told the output "git version"

  Scenario: An edit proposed by the model waits for approval and lands in the agent's worktree only
    Given a Taco agent runs on a node on the branch "agent/example" with a scripted model
    And the model will create "src/answer.rs" with "pub fn made_by_the_agent() {}\n"
    And the model will answer "The file is added."
    When the agent is given the task "Add the answer function"
    And the agent waits for an answer
    Then the tablet shows the request with the proposed edit of "src/answer.rs"
    And the file "src/answer.rs" does not exist in the agent's worktree yet
    When the user allows it once on the tablet
    Then the file "src/answer.rs" is in the agent's worktree
    And the repository's working branch does not have "src/answer.rs"

  Scenario: The edits of the model are reviewed in the diff view and accepted
    Given a Taco agent runs on a node on the branch "agent/example" with a scripted model
    And the model has added two files on the agent's branch
    When the user opens the review on the tablet
    Then the diff view lists the two files as changes
    And accepting a change merges it into the working branch

  Scenario: A cancelled run stops the model server from generating
    Given a Taco agent runs on a node on the branch "agent/example" with a scripted model
    And the model will go on writing until it is stopped
    When the agent is given the task "Write a very long report"
    And the agent is writing
    And the tablet cancels the agent's turn
    Then the agent is idle again after the cancel
    And the model server saw the connection close
