Feature: Workspace files and Explorer actions
  Files and folders can be created, renamed and deleted from the Explorer, with open tabs updated
  and language picked from the file extension.

  Background:
    Given the demo project is open

  @headless @windows @android @files
  Scenario: Creating a new file with an extension opens it with the matching language
    When I click the button "Explorer actions"
    And I click the menu item "New file..."
    Then the dialog "New file" is shown
    When I type "notes.md"
    And I press "enter"
    Then the tree item "notes.md" is shown
    And the tab "notes.md" is shown
    And the status line contains "Markdown"
    And the project file "notes.md" equals ""

  @headless @windows @android @files
  Scenario: Creating a new folder adds it to the Explorer tree
    When I click the button "Explorer actions"
    And I click the menu item "New folder..."
    Then the dialog "New folder" is shown
    When I type "docs"
    And I press "enter"
    Then the tree item "docs" is shown

  @headless @windows @android @files
  Scenario: Renaming an open file updates its tab and language
    When I open "README.md" from the file tree
    Then the tab "README.md" is shown
    When I click the tree item "README.md"
    And I press "f2"
    Then the dialog "Rename file" is shown
    When I type "config.json"
    And I press "enter"
    Then the tree item "config.json" is shown
    And the tree item "README.md" is not shown
    And the tab "config.json" is shown
    And the status line contains "JSON"
    And the project file "README.md" is missing

  @headless @android @files
  Scenario: Deleting an open file asks for confirmation and marks its tab as deleted
    When I open "README.md" from the file tree
    Then the tab "README.md" is shown
    When I click the button "Explorer actions"
    And I click the menu item "Delete..."
    Then the dialog "Delete file" is shown
    When I click the button "Cancel"
    Then the dialog "Delete file" is not shown
    And the tree item "README.md" is shown
    When I click the button "Explorer actions"
    And I click the menu item "Delete..."
    Then the dialog "Delete file" is shown
    When I click the button "Delete permanently"
    Then the project file "README.md" is missing
    And the tree item "README.md" is not shown
    And the tab "README.md (deleted)" is shown
