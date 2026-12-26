# ADR 0006: Device names

- **Status:** Accepted (2026-12-16), changed on 2026-12-26: the computers' real names instead of two words made up for them.
- **Context:** A device was called by its address in one list and by the start of its certificate fingerprint in another, so nobody could tell that both were the same machine. The user asked for two-word names, and a MAC address behind them. After using them, they asked for the actual device names.

## Decision

1. **The certificate fingerprint is the identity**, as it already was for approvals. A MAC address would be worse: Macs change it per network, it is not visible through a router, and anyone can copy it.
2. **A device is called what the computer is called**: the "Computer Name" of macOS, the device name of Windows (crate `device-names`, read when the service starts). Only the machine itself knows it, so until it has told, others show the start of its certificate: "Device ab:cd:ef:01".
3. **The user can give the machine they sit at another name for Perry** (`name` in its config), without renaming the computer. It tells the devices it is connected with, and they remember the last name (`[device_names]`, by fingerprint).
4. **What is shown:** a name typed on this machine (the description in `[authorized_fingerprints]`, unless it is the automatic "approved via Perry …"), else the name the device gave itself, else the start of its certificate. A client nobody has connected to yet is called by its address. If an allowed device or this one has the same name, the start of the code is added in parentheses.
5. **A client is linked to its device** by `fingerprint` in its `[[clients]]` entry (`ClientState::fingerprint` over IPC). Who answers where this side connects is the client, also if it was another device before. Who connects from the client's address is, if no other client has that address or that device and the client was none so far.
6. **Names prove nothing.** Anyone can call a computer anything. The approval shows the whole fingerprint, called "security code", and asks to compare it. The field for a name in the approval is gone: the device has one. A device that is removed loses the name it gave itself.
7. **Names from others are untrusted text:** at most 32 characters, without control, invisible and direction-changing characters, cleaned when received, read from the config and shown. They are not logged and are never part of a path or a command.

### Messages

`src/device_names.rs`, over the connections that carry the input, in both directions:

- *Announcement:* `0xFE`, version, and an 8-byte digest of the name the sender knows the receiver by. 10 bytes, sent in answer to each announcement of ADR 0005 decision 8, so twice a second.
- *Name:* `0xFF` and the name, empty if the computer has none. Sent only in answer to an announcement with another digest.

Versions without synced settings announce nothing and so get neither; they would end the connection on more than 21 bytes. The version with synced settings but without names skips the announcement and never sends one, so it gets no name. What is lost is repeated by the next announcement. Both sides must allow each other at that moment.

### Saving

What the service finds out by itself (clients' fingerprints, others' names) is saved a second later, once, by changing only these keys in `config.toml`: comments stay. If the file has a mistake or was edited and not read yet, it is left alone and tried again later.

## Consequences

- The previous version ignores the new keys, but drops them when it saves the config; they are found out again, except the machine's own `name`.
- A name typed on approval in an earlier version wins over the one the device gives itself. It can be changed in `[authorized_fingerprints]`.
- After a rename, a machine that has not allowed this one yet shows the start of its certificate. The window says so.
- Finding a device whose address has changed builds on this: ADR 0009, which also changes decision 5.
