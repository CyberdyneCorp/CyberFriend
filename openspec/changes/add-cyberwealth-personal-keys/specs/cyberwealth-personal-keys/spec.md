## ADDED Requirements

### Requirement: A connected-app key is taken only in a direct message

The system SHALL store a person's CyberWealth connected-app key only when the
person sends it in a direct message with the assistant, as a message
containing one whole key or through the connect command. It SHALL NOT store a
key sent anywhere else.

#### Scenario: Key sent in a DM
- WHEN a person sends a message containing one well-formed key in a direct message
- THEN the key SHALL be stored for that person
- AND the reply SHALL identify the key by its last four characters only

#### Scenario: Connect command outside a DM
- WHEN the connect command, or any command, carries a key outside a direct message
- THEN nothing SHALL be stored
- AND the reply SHALL be visible only to the person

#### Scenario: Incomplete key
- WHEN a direct message contains `cwk_` but no well-formed key
- THEN nothing SHALL be stored and the reply SHALL say so

#### Scenario: Opted-out person
- WHEN a person who has opted out sends a key
- THEN nothing SHALL be stored

### Requirement: A key never reaches a model, a trace, memory or a reply

A message or command text carrying `cwk_` SHALL NOT be answered as a question,
sent to a model, traced, remembered or stored as a suggestion or a scheduled
question. No reply, listing or log SHALL contain a stored key; only its last
four characters MAY be shown, and only to its owner.

#### Scenario: Key in a DM
- WHEN a person sends a key in a direct message
- THEN no model SHALL be called and no conversation turn SHALL be recorded for it

### Requirement: Keys are encrypted at rest and bound to their owner and server

The system SHALL store a key only encrypted under a server secret, with the
person, the key kind and the address (scheme, host and port) of the configured
CyberWealth server bound into the encryption, and SHALL keep the key feature
off when the server secret is not configured or unusable. A key stored without
an address SHALL be bound to the configured one when it is first used.

#### Scenario: Server moved to another address
- WHEN the `cyberwealth` server is configured at an address other than the one a key was bound to
- THEN the key SHALL NOT decrypt and SHALL NOT be sent
- AND the person SHALL be treated as having no key until they connect again or the address is restored

#### Scenario: Key stored before keys were bound to an address
- WHEN such a key is first used
- THEN it SHALL be sent to the configured server and stored bound to its address

#### Scenario: Ciphertext moved to another person
- WHEN a stored ciphertext is copied onto another person's row
- THEN it SHALL NOT decrypt, and no key SHALL be used for that person

#### Scenario: Server secret unset
- WHEN the server secret is not configured
- THEN a key sent in a DM SHALL be refused and nothing SHALL be stored

### Requirement: A key is the bearer only on its owner's personal calls in their DM

The system SHALL send a person's key as the bearer only on a personal (`my_`)
tool call to CyberWealth made for an answer delivered to that person's direct
messages, over a connection used for that call alone. Every other call SHALL
NOT carry it.

#### Scenario: Personal call in the owner's DM
- WHEN a run answering in a person's DM calls a personal CyberWealth tool and the person has a key
- THEN the call SHALL carry that person's key and no other credential

#### Scenario: Public call
- WHEN a run calls an `intel_` tool, in a DM or a channel
- THEN the call SHALL NOT carry any person's key

#### Scenario: No key
- WHEN a run in a person's DM calls a personal CyberWealth tool and the person has no key
- THEN nothing SHALL be sent to the server
- AND the invocation SHALL be recorded as refused

#### Scenario: Key refused by CyberWealth
- WHEN CyberWealth answers `401` to a person's key
- THEN the result SHALL be reported as a refused key
- AND the server SHALL remain available for other calls

#### Scenario: Plain-text transport
- WHEN the CyberWealth server is not reached over HTTPS, other than on localhost
- THEN no person's key SHALL be sent to it

### Requirement: Personal tools the service identity cannot list are registered

When keys are on, an allowlisted personal (`my_`) tool on the CyberWealth
server SHALL be registered even if the server's listing for the deployment's
own identity does not include it. Any other allowlisted tool missing from a
reachable server's listing SHALL remain a startup error.

#### Scenario: Unlisted personal tool
- WHEN the service identity's listing omits an allowlisted `my_` tool and keys are on
- THEN the tool SHALL be registered as personal, read-only only if the operator declared it so

### Requirement: Keys are listed and deleted with the person's other data

The privacy command SHALL list a person's connected-app keys by service, last
four characters and date in a DM, and count them in a server channel. Forget
(everywhere, or in a DM), delete everything, opting out and deleting the
person SHALL delete the key.

#### Scenario: Forget everywhere
- WHEN a person forgets everywhere, or forgets in their DM
- THEN their key SHALL be deleted and the reply SHALL say so

#### Scenario: Opt-out or delete everything
- WHEN a person opts out or deletes everything
- THEN their key SHALL be deleted in the same transaction as the rest of their derived data

### Requirement: A key is shown and forgotten like a personal fact

"What do you know about me?" SHALL list the person's CyberWealth key beside
their facts, by its last four characters only ("CyberWealth key: …Nd4k" /
"Chave do CyberWealth: …Nd4k"), in a direct message only; in a server channel
the listing SHALL NOT mention a key, nor whether one exists. Asking for the
key by name ("what's my CyberWealth key?" / "qual é a minha chave do
cyberwealth?") SHALL answer with its last four characters in a DM, say none is
saved when there is none, and give the same fixed reply as other DM-only facts
in a channel whether or not one is held. "Forget my CyberWealth key" /
"esqueça minha chave do cyberwealth" SHALL delete that key and no fact,
confirmed in the asker's language. Showing a key SHALL read only its stored
last four characters, never open the sealed key. Sending a new key SHALL
replace the old one.

#### Scenario: Listed in a DM
- WHEN a person with a key asks "o que você sabe sobre mim?" in a DM
- THEN the reply SHALL include "Chave do CyberWealth: `…<last four>`" and no other part of the key

#### Scenario: Not mentioned in a channel
- WHEN the same person asks "what do you know about me?" in a server channel
- THEN the reply SHALL NOT mention a CyberWealth key

#### Scenario: Forgotten in words
- WHEN a person with a key and an email says "esqueça minha chave do cyberwealth"
- THEN the key SHALL be deleted, the email kept, and the reply SHALL be in Portuguese

#### Scenario: Replaced
- WHEN a person with a key sends a new key in a DM
- THEN only the new key SHALL be held, listed by its own last four characters

### Requirement: A key posted in a channel is never archived

A channel message containing `cwk_` SHALL NOT be archived, whether captured
live, edited or backfilled, and SHALL NOT be answered. Its author SHALL be
warned by direct message to revoke the key.

#### Scenario: Key pasted in a channel
- WHEN a person posts a message containing `cwk_` in a server channel
- THEN the message SHALL NOT be archived or answered
- AND the author SHALL receive a direct message telling them to revoke the key and send a new one only in a DM
