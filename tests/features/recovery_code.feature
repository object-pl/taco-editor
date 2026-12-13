@headless
Feature: The recovery code of a group
  A group is created with a recovery code of 12 words. The code is shown once and stored nowhere,
  and its public key is the group id. Only a member list signed with it changes who is in the
  group (docs/security.md, "Membership signed by device keys and the recovery key"; spec 11.1).
  The editor runs on a device that is in no group yet. The words of the code are drawn as text
  without an accessibility node; the test learns them the way a screen reader user does, with
  "Read the words aloud". The remote scenarios use a git repository on this machine as the
  session remote of three devices.

  Scenario: Creating a group in the editor shows the code once, and only after a confirmation
    Given the editor of a device in no group shows the Group panel
    When I click the button "Pair a device"
    Then the dialog "Recovery code of the new group" is shown
    And the group "Recovery code, 12 words" holds none of the words of the code
    And the button "Create the group" is not enabled
    When I click the button "Read the words aloud"
    Then the group "Recovery code, 12 words" holds the 12 words of the code
    When I click the button "Hide the words from screen readers"
    Then the group "Recovery code, 12 words" holds none of the words of the code
    And this device is in no group
    When I tick "I have written the 12 words down" and type back the words asked for
    And I click the button "Create the group"
    Then this device is in the group whose id is the public key of the 12 words
    And no node of the tree holds the words of the code

  Scenario: Cancel in the window of the code creates no group
    Given the editor of a device in no group shows the Group panel
    When I click the button "Pair a device"
    Then the dialog "Recovery code of the new group" is shown
    When I click the button "Cancel"
    Then the dialog "Recovery code of the new group" is not shown
    And this device is in no group

  Scenario: taco-node init shows the code only on a terminal
    Given an empty group folder
    When "taco-node init --name studio" runs on the empty group folder
    Then the command fails and its error contains "shown only on a terminal"
    And the empty group folder holds no group

  @unix_host
  Scenario: taco-node init writes the code to a new file that only its owner can read
    Given an empty group folder
    When "taco-node init --name studio" runs on the empty group folder with --recovery-code-file "studio-code.txt"
    Then the command succeeds and its output contains "Write the 12 words down"
    And the file "studio-code.txt" holds the recovery code of the group in the folder
    And the output of the command does not hold the words of the code
    And on Unix, only the owner can read or write the file "studio-code.txt"

  @windows_host
  Scenario: taco-node init on Windows refuses a code file and creates no group
    Given an empty group folder
    When "taco-node init --name studio" runs on the empty group folder with --recovery-code-file "studio-code.txt"
    Then the command fails and its error contains "recovery code on a terminal only"
    And the empty group folder holds no group

  Scenario: taco-node init does not write the code over a file that exists
    Given an empty group folder
    And a file "studio-code.txt" with the text "shopping list" in the folder for code files
    When "taco-node init --name studio" runs on the empty group folder with --recovery-code-file "studio-code.txt"
    Then the command fails and its error contains "exists"
    And the file "studio-code.txt" still holds "shopping list"
    And the empty group folder holds no group

  Scenario: A members ref signed with a device key changes nothing
    Given a git remote on this machine that holds the member lists of a group of three devices: "studio", "tablet" and "workshop"
    When "tablet" puts on the members ref a list of the next epoch that removes "studio" and adds a new key, signed with its own device key
    And "studio" and "workshop" read the members ref
    Then the group of "studio" is at epoch 1 and admits "studio", "tablet" and "workshop"
    And the group of "workshop" is at epoch 1 and admits "studio", "tablet" and "workshop"
    And neither admits the key that the forged list added

  Scenario: A members ref signed with the recovery key of another group changes nothing
    Given a git remote on this machine that holds the member lists of a group of three devices: "studio", "tablet" and "workshop"
    When "tablet" puts on the members ref a list of the next epoch that removes "studio" and adds a new key, signed with the recovery key of another group
    And "studio" and "workshop" read the members ref
    Then the group of "studio" is at epoch 1 and admits "studio", "tablet" and "workshop"
    And the group of "workshop" is at epoch 1 and admits "studio", "tablet" and "workshop"
    And neither admits the key that the forged list added

  Scenario: A peer list from before a removal is not taken after it
    Given a git remote on this machine that holds the member lists of a group of three devices: "studio", "tablet" and "workshop"
    And each of them has published its address to the peer list
    And the peer list on the remote now is kept
    When "tablet" is removed with the recovery code on "studio" and "workshop" takes the new list
    And "studio" publishes its address again
    And the kept peer list is put back on the remote
    Then "workshop" reads the peer list as one of an earlier epoch and takes no address from it
