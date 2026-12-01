@headless @multi-device
Feature: No data loss
  Alpha criterion 7: no data is lost in the cases the spec lists. The external change cases
  that already run are in external_change.feature; these need sessions and a network that can
  be cut.

  Background:
    Given the desktop and the tablet belong to one group

  Scenario: Unsaved text survives the app being killed
    Given a buffer has unsaved text and a snapshot was taken
    When the app process is killed and started again
    Then the buffer opens with the unsaved text

  Scenario: Two devices edit the same file and neither overwrites the other
    Given two devices have the same file open
    When both save different text
    Then one text is on the working branch and the other is on a fork branch
