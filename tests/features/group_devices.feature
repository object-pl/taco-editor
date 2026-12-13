@headless
Feature: Removing a device from the group
  A device of the group removes another one with the recovery code of the group, in the Group panel
  or with `taco-node group remove` (docs/security.md, "Removing a device" and "Membership signed by
  device keys and the recovery key"; spec 11.1). The removed device is refused by the group's
  services from then on, the other devices learn the removal from the device that made it, and the
  same machine comes back only by pairing again under a new key. Three nodes of one group run in the
  test on loopback, without a relay; the test keeps the recovery code the group was created with.
  Whether a node admits a device is asked with a call under that device's key.

  Background:
    Given three nodes of one group run on this machine: "studio", "tablet" and "workshop"

  Scenario: A device is removed from the Group panel with the recovery code
    Given the editor of "studio" shows the Group panel
    When I click a tree item containing "(this device)"
    Then no button containing "from group..." is shown
    When I click a tree item containing "tablet"
    And I click the button "Remove tablet from group..."
    Then the dialog names "tablet" with its short id
    When I type the recovery code of the group into the password input "Recovery code"
    And I click the button "Remove 1 device"
    Then no tree item containing "tablet" is shown
    And "studio" refuses "tablet" because it is not a member of the group

  Scenario: A device is removed with taco-node
    When "taco-node group remove tablet --yes --recovery-code-stdin" runs on the group folder of "studio" with the recovery code on standard input
    Then the command succeeds and its output contains "is removed from the group"
    And the output of the command names "tablet" with its short id
    And "studio" refuses "tablet" because it is not a member of the group

  Scenario: The removed device is refused and a third device learns the removal
    Given "studio" answers "tablet"
    And "workshop" answers "tablet"
    When "taco-node group remove tablet --yes --recovery-code-stdin" runs on the group folder of "studio" with the recovery code on standard input
    Then "studio" refuses "tablet" because it is not a member of the group
    And within 20 seconds "workshop" refuses "tablet" because it is not a member of the group
    And "workshop" answers "studio"

  Scenario: The removed machine pairs again and is a member again
    Given "taco-node group remove tablet --yes --recovery-code-stdin" ran on the group folder of "studio" with the recovery code on standard input
    And "studio" refuses "tablet" because it is not a member of the group
    When "tablet" leaves the group
    And "tablet" joins the group with a code that "studio" shows
    Then "tablet" is in the group again under a new key
    And "studio" answers "tablet"

  Scenario: The devices that only the removed device added are ticked to leave with it
    Given "tablet" has added a device "phone" that "studio" knows of
    And the editor of "studio" shows the Group panel
    When I click a tree item containing "tablet"
    And I click the button "Remove tablet from group..."
    Then the device "tablet" is ticked to leave
    And the device "phone" is ticked to leave
    And the device "workshop" is not ticked to leave
    When I type the recovery code of the group into the password input "Recovery code"
    And I click the button "Remove 2 devices"
    Then "studio" refuses "tablet" because it is not a member of the group
    And "studio" refuses "phone" because it is not a member of the group
    And "studio" answers "workshop"

  Scenario: A device that only the removed device added stays when it is unticked
    Given "tablet" has added a device "phone" that "studio" knows of
    And the editor of "studio" shows the Group panel
    When I click a tree item containing "tablet"
    And I click the button "Remove tablet from group..."
    And I untick the device "phone"
    Then the device "phone" is not ticked to leave
    When I type the recovery code of the group into the password input "Recovery code"
    And I click the button "Remove 1 device"
    Then "studio" refuses "tablet" because it is not a member of the group
    And "studio" answers "phone"

  Scenario: A recovery code of another group removes nothing from the Group panel
    Given the editor of "studio" shows the Group panel
    When I click a tree item containing "tablet"
    And I click the button "Remove tablet from group..."
    And I type the recovery code of another group into the password input "Recovery code"
    Then the dialog says "This is not the recovery code of this group"
    And the button "Remove 1 device" is not enabled
    When I click the button "Remove 1 device"
    And I wait 2 seconds
    Then the group of "studio" is still at epoch 1
    And "studio" answers "tablet"
    And "workshop" answers "tablet"

  Scenario: taco-node group list names the devices removed with the recovery code
    Given "taco-node group remove tablet --yes --recovery-code-stdin" ran on the group folder of "studio" with the recovery code on standard input
    When "taco-node group list" runs on the group folder of "studio"
    Then the command succeeds and its output contains "Removed with the recovery code:"
    And the output of the command lists "tablet" under "Removed with the recovery code:" and not among the members

  Scenario: taco-node group remove with a recovery code of another group removes nothing
    When "taco-node group remove tablet --yes --recovery-code-stdin" runs on the group folder of "studio" with the recovery code of another group on standard input
    Then the command fails and its error contains "another group"
    And the group of "studio" is still at epoch 1
    And "studio" answers "tablet"

  Scenario: taco-node group remove reads no code from a pipe without --recovery-code-stdin
    When "taco-node group remove tablet --yes" runs on the group folder of "studio" with the recovery code on standard input
    Then the command fails and its error contains "--recovery-code-stdin"
    And the group of "studio" is still at epoch 1
    And "studio" answers "tablet"
