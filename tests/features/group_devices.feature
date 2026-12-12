@headless
Feature: Removing a device from the group
  A device of the group removes another one in the Group panel or with `taco-node group remove`
  (docs/security.md, "Removing a device"; spec 11.1). The removed device is refused by the group's
  services from then on, the other devices learn the removal from the device that made it, and the
  same machine comes back only by pairing again under a new key. Three nodes of one group run in the
  test on loopback, without a relay. Whether a node admits a device is asked with a call under that
  device's key.

  Background:
    Given three nodes of one group run on this machine: "studio", "tablet" and "workshop"

  Scenario: A device is removed from the Group panel after a confirmation that names it
    Given the editor of "studio" shows the Group panel
    When I click a tree item containing "(this device)"
    Then no button containing "from group..." is shown
    When I click a tree item containing "tablet"
    And I click the button "Remove tablet from group..."
    Then the dialog names "tablet" with its short id
    When I click the button "Remove from group"
    Then no tree item containing "tablet" is shown
    And "studio" refuses "tablet" because it is not a member of the group

  Scenario: A device is removed with taco-node
    When "taco-node group remove tablet --yes" runs on the group folder of "studio"
    Then the command succeeds and its output contains "is removed from the group"
    And the output of the command names "tablet" with its short id
    And "studio" refuses "tablet" because it is not a member of the group

  Scenario: The removed device is refused and a third device learns the removal
    Given "studio" answers "tablet"
    And "workshop" answers "tablet"
    When "taco-node group remove tablet --yes" runs on the group folder of "studio"
    Then "studio" refuses "tablet" because it is not a member of the group
    And within 20 seconds "workshop" refuses "tablet" because it is not a member of the group
    And "workshop" answers "studio"

  Scenario: The removed machine pairs again and is a member again
    Given "taco-node group remove tablet --yes" ran on the group folder of "studio"
    And "studio" refuses "tablet" because it is not a member of the group
    When "tablet" leaves the group
    And "tablet" joins the group with a code that "studio" shows
    Then "tablet" is in the group again under a new key
    And "studio" answers "tablet"
