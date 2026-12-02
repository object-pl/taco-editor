@internet
Feature: Taco over the real internet
  A headless node on a machine on another network (a VPS), a node on this one and a private git remote as the meeting
  point of the group. These scenarios run only with TACO_DRIVER=internet and the environment of
  scripts/internet-check.sh (VPS_SSH, GIT_REMOTE, TACO_SESSION_TOKEN); no CI job sets them, so the
  tag @internet keeps them out of every other run. Each step runs one check of the script, which
  prints key=value lines. The evidence of the runs is in docs/internet-check/.

  Scenario: A test run announced here runs on the node on the VPS
    When I run the internet check "tasks auto"
    Then the result "ran_on" is "vps"
    And the result "task_exit" is "0"
    And the result "streamed_output" is "yes"
    And the result "seconds" is below 90

  Scenario: The same run with direct paths blocked goes through the relay
    When I run the internet check "tasks relay"
    Then the result "ran_on" is "vps"
    And the result "task_exit" is "0"
    And the result "final_path" is "relay"
    And the result "seconds" is below 90

  Scenario: A session written here is opened on the VPS through the git remote
    When I run the internet check "handover"
    Then the result "session_open_here" is "yes"
    And the result "lease_released" is "yes"
    And the result "opened_on_vps" is "yes"
    And the result "file_restored" is "yes"
    And the result "seconds_from_release_to_restore" is below 60

  Scenario: The browser client edits a project on the VPS through the relay
    When I run the internet check "browser"
    Then the result "browser_exit" is "0"
    And the result "browser_saved" is "yes"
    And the result "browser_problems" is at least 1

  Scenario: The peer list on the git host is ciphertext
    When I run the internet check "peers-ref"
    Then the result "peers_ref_format" is "age"
    And the result "peers_ref_readable_addresses" is "0"
