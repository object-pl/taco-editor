@pending @multi-device
Feature: Session handover between devices
  Alpha criterion 2: a session closed on the desktop opens on the tablet in the same state
  within 10 seconds on the home network. Needs two app instances and a session remote
  (phase 6 UI for "wait or take").

  Scenario: A session closed on the desktop opens on the tablet
    Given the desktop and the tablet belong to one group
    And the desktop has two tabs open, one with unsaved text, and the caret on line 12
    When the desktop closes the session
    And the tablet takes the session
    Then within 10 seconds the tablet shows the same two tabs, the unsaved text and the caret on line 12

  Scenario: A cut off device ends on a fork branch
    Given the desktop holds the session and is cut off from the network
    When the tablet takes the session
    And the desktop reconnects
    Then the desktop's unsaved work is on a branch named "fork/" and nothing was overwritten
