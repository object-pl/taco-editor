@headless @windows
Feature: Terminal panel
  The terminal runs a program on the local PTY of the desktop. It is not part of the tablet's
  first scenarios: Android has no shell the app can start.

  Background:
    Given the demo project is open

  Scenario: A command typed in the terminal prints its output
    When I press "ctrl-j"
    Then the terminal "Terminal" is focused
    When I type "echo taco-pty-works"
    And I press "enter"
    Then the terminal shows the line "taco-pty-works"
    When I press "ctrl-j"
    Then the terminal "Terminal" is not shown
