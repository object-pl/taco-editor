@headless
Feature: Encrypted traffic between machines
  Whatever one machine sends another carries no readable project content, keys or output, and
  the other side is checked before anything is answered (docs/security.md). Each scenario plants
  a marker string in what is sent, records the bytes on the wire with a proxy that sits in the
  path, and looks for the marker in the recording. A control scenario shows that the same proxy
  does see plain text, so an empty result means something.

  Background:
    Given the planted marker is "MARKER-7f3a9c1e-secret-source-line"

  Scenario: The recording proxy sees plain text
    When the marker is sent as plain text through a recording proxy
    Then the recording contains the marker

  Scenario: Pairing on the local network is encrypted
    Given a device shows a pairing code on the local network
    When a new device named after the marker pairs through a recording proxy
    Then the pairing succeeds and both devices list each other
    And the recording of the pairing carries at least 200 bytes in each direction
    And the recording of the pairing does not contain the marker
    And the recording of the pairing does not contain any part of the code

  Scenario: Pairing through a relay is encrypted when the local network path is unreachable
    Given a device shows a pairing code through a relay that runs in the test and on the local network
    When a new device named after the marker pairs while the local network path is unreachable
    Then the pairing succeeds and both devices list each other
    And the recording of the pairing holds the relay's plain http request
    And the recording of the pairing carries at least 200 bytes in each direction
    And the recording of the pairing does not contain the marker

  Scenario: Someone who knows only the address of the pairing port gets no answer
    Given a device shows a pairing code on the local network
    When a stranger sends a join request in the clear to the pairing port
    Then the stranger receives no answer
    And the host still lists one device
    And the code still pairs a new device

  Scenario: Task output between two nodes through a plain http relay is encrypted
    Given two nodes of one group that reach each other only through a relay on plain http
    When each node sends the other a chunk of task output containing the marker
    Then each node receives the chunk it was sent
    And the recording of the relay traffic is larger than the two chunks
    And the relay's plain http request is in the recording
    And the recording of the relay traffic does not contain the marker

  Scenario: A device that is not on the signed list cannot connect
    Given two nodes of one group and a third device that is not on the signed list
    When the third device sends a chunk containing the marker to the first node
    Then the call is refused because the device is not a member of the group
    And the first node received nothing

  Scenario: A device that was removed from the list is refused on its next call
    Given two nodes of one group and a third device that is not on the signed list
    When the second node sends a chunk to the first node and then is removed from the list
    And the second node sends another chunk to the first node
    Then the call is refused because the device is not a member of the group
    And the first node received exactly one chunk

  Scenario: A node is not answered by a device that holds another key
    Given two nodes of one group and a third device that is not on the signed list
    When the first node calls the second node at the address of the third device
    Then the call fails
    And the third device received nothing

  Scenario: Remotes that are not encrypted are refused
    Given the session remotes "http://192.0.2.10/project.git", "http://git.example.com/project.git", "git://192.0.2.10/project.git" and "ext::sh -c id"
    When a session store is opened for each of them
    Then each of them is refused

  Scenario: Remotes that are encrypted or on this machine are accepted
    Given the session remotes "https://git.example.com/project.git", "ssh://git@git.example.com/project.git", "git@git.example.com:me/project.git" and "http://127.0.0.1:8080/project.git"
    When a session store is opened for each of them
    Then each of them is accepted

  Scenario: The web bundle server gives out bundle files and nothing of the group
    Given a bundle folder next to a group folder that holds the marker
    When the bundle is requested, and so are the group's files by path
    Then the bundle is served
    And no answer contains the marker

  Scenario: The peer list on the git remote holds no address in clear
    Given a git remote on this machine that holds the peer list of a group of two devices
    When each device publishes an address that names the marker and an IP address
    Then the peers ref points at an encrypted file
    And the stored peer list contains neither the marker nor the IP addresses in clear
    And the same list without encryption contains both
    And each device reads the address of the other one back
