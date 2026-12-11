Feature: Panels
  Every panel is a card that the rail and the View menu show and hide, that has a "..." menu in its
  header (maximize, hide; split for an editor) and that keeps its place and size while it is hidden.

  Background:
    Given the demo project is open

  @headless @windows
  Scenario: A panel is shown and hidden from the rail
    Then the button "Terminal" is toggled off
    And the region "Terminal" is not shown
    When I click the button "Terminal"
    Then the button "Terminal" is toggled on
    And the region "Terminal" is shown
    And the region "Explorer" is shown
    When I click the button "Terminal"
    Then the region "Terminal" is not shown
    And the button "Terminal" is toggled off

  @headless @windows
  Scenario: The editor can be hidden and shown like the others
    When I click the button "Editor"
    Then the region "Editor" is not shown
    And the region "Explorer" is shown
    When I click the button "Editor"
    Then the region "Editor" is shown

  @headless @windows
  Scenario: A panel is maximized from its menu and Escape restores the others
    When I click the button "Explorer panel menu"
    And I click the menu item "Maximize panel"
    Then the region "Explorer" is shown
    And the region "Editor" is not shown
    When I press "escape"
    Then the region "Editor" is shown

  @headless @windows
  Scenario: A panel is hidden from its menu
    When I click the button "Explorer panel menu"
    And I click the menu item "Hide panel"
    Then the region "Explorer" is not shown
    And the button "Explorer" is toggled off
    When I click the button "Explorer"
    Then the region "Explorer" is shown

  @headless @windows
  Scenario: The View menu shows which panels are open
    When I click the menu item "View"
    And I click the menu item "Panels"
    Then the menu item check box "Explorer" is toggled on
    And the menu item check box "Terminal" is toggled off
    When I click the menu item check box "Terminal"
    Then the region "Terminal" is shown

  @headless @windows
  Scenario: The editor is split from the View menu and the new editor is closed from its menu
    When I click the menu item "View"
    And I click the menu item "Editor"
    And I click the menu item "Split right"
    Then the region "Editor 2" is shown
    And the region "Editor" is shown
    When I click the button "Editor 2 panel menu"
    And I click the menu item "Close panel"
    Then the region "Editor 2" is not shown

  @headless @windows
  Scenario: An editor is split from the menu of its own panel
    When I click the button "Editor panel menu"
    And I click the menu item "Split down"
    Then the region "Editor 2" is shown
    And the region "Editor" is shown
