# Pairing with a music player

The owner runs `cassist-engine player pair` and enters the address and the code in
the app. The code works once, within 5 minutes. The app sends it to the player, gets
a pairing, and stores it. The [player's guide](../docs/local-player.md#pairing-devices)
describes the player's side.

| Part | What it does |
| --- | --- |
| `PairingCode` | Checks the address and the code. Nothing is sent before both fit together. |
| `HomeNetwork`, `NetworkChoice` | Find the network that leads to the player. |
| `PairingClient` | Sends the code, repeats the same request if needed, and reads the answer. |
| `PairingFile`, `AndroidKeyStoreKey` | Store the pairing and the marks. |
| `PairingFlow` | Puts these steps in order and gives one outcome. |

`Home` uses these parts for the screens, and opens the connection while the app is visible.

## What is stored

One file holds at most one pairing: the address, the player's key pin, the token, the
permission (`read` or `control`), when it would have ended without any use, when it was
made, and whether it has worked. Only the player decides when it really ends: 90 days after
its last use. It also holds the marks below.

- The file is `pairing` in the folder that the caller gives. That has to be
  `getNoBackupFilesDir()`. The manifest also turns off backup and the transfer to a new
  phone.
- It has a version byte, a random 12-byte IV and AES-256-GCM. The purpose and the
  version are part of what is authenticated. At most 4096 bytes are read.
- The key is in the Android Keystore. It cannot be exported and needs no unlocking by
  the owner. Without the key the file is useless.
- Each change writes `pairing.new`, syncs it, renames it and syncs the folder. After a
  crash there is the old content or the new one. If the file system says that it cannot
  sync a folder, the change still counts as saved.
- The code itself is never stored. No error or log text holds an address, code or token.
  Java may keep copies in memory for a while.

`PairingFile.load()` gives one of four states:

| State | Meaning | What helps |
| --- | --- | --- |
| `EMPTY` | No pairing. | Pair. |
| `PAIRED` | There is a pairing. | |
| `UNAVAILABLE` | The key store or the disk failed three times in half a second. The pairing may be fine. | Try again later. `forget()` refuses. |
| `UNREADABLE` | The file is damaged, from a newer version, or its key is gone. | `forget()`, then pair again. |

An unread file is never taken for an empty one, and never overwritten.

## The marks

A crash or a lost answer can leave a pairing on the player that this phone does not
know. So the app writes a mark before it sends a code: the SHA-256 of the code's secret
part, and that an attempt is open.

- A code with a mark is never sent again. The last 8 marks are kept.
- If the code was certainly not sent, exactly its mark is taken back.
- A saved pairing or a clear refusal ends its own attempt.
- An attempt that was open before stays open, also after a new success. Only the
  owner's "Done" (`endAttempt()`) ends it, after a look at the player's list.
- `forget()` deletes the pairing, the marks and the key. It does not remove the pairing
  from the player. It also forgets that an attempt was open. So after `UNREADABLE` the
  owner should look at the player's list.

## Outcomes

"Sent" means that the code may have left the phone in this run. "Still works" is about
this app and assumes that the 5 minutes are not over.

| Outcome | Sent? | Code still works? | Meaning |
| --- | --- | --- | --- |
| `PAIRED` | yes | no | The pairing is stored. |
| `PAIRED_AGAIN` | yes | no | Stored in place of an earlier one, which may still be on the player. |
| `INVALID_ADDRESS`, `INVALID_CODE`, `ADDRESS_MISMATCH` | no | yes, once the input is right | The input is wrong. |
| `OTHER_PLAYER` | no | yes | Another player is paired. Remove that pairing first. |
| `NO_LOCAL_NETWORK` | no | yes | No home network leads to the player, or the search could not start. |
| `CANNOT_REACH` | no | yes | No connection to the player. |
| `NOT_CONFIRMED` | no | yes | The other side did not prove that it is this player. A wrong date or time on the phone can also cause this. |
| `CANCELLED` | no | yes | The owner stopped it in time. |
| `NOT_SAVED` | no | yes | The mark could not be saved. |
| `STORE_UNAVAILABLE` | no | yes | The stored file cannot be read now. Try again later. |
| `UNREADABLE` | no | yes | The stored file is damaged and has to be deleted first. |
| `SENT_BEFORE` | not again | no | This phone has sent this code before. |
| `CODE_REFUSED` | yes | no | The player refused the code. There is no new pairing. |
| `UNCERTAIN` | yes | no | An unknown pairing may be on the player. The attempt stays open. |

There is one exception to "yes". If the disk or the key store fails while the mark is taken back, the
code gives `SENT_BEFORE` the next time and the attempt stays open. The outcome still
names the first problem.

After `UNCERTAIN` the owner looks at `cassist-engine player paired`, removes what is
too much with `unpair`, and chooses "Done". An older pairing in the app stays as it was.

Cancelling does not always give `CANCELLED`. After the code was sent it gives
`UNCERTAIN`, or the player's answer if that was already there.

## Retries

- A code is only repeated inside one run, with the same request, so the player gives the
  same pairing. The limit is 60 seconds from the first sending. Time in which the phone
  sleeps does not count.
- After a lost connection, the next try comes after one second. If nothing was sent yet,
  there is no second try.
- `429` and `503` need a valid `Retry-After`, and the app waits that long. `429` means
  that the player did nothing. `503` can mean that it is still saving. So a refusal, a
  cancellation or the time limit after a `503` is `UNCERTAIN`. A run that only ever got
  `429` also ends as `UNCERTAIN`: the code has left the phone, so the app does not call
  it unsent.
- The player gives a pairing only once. If it cannot be stored, the app tries three more
  times within about 4 seconds, plus the time that the disk and the key store take. Then
  it reads the file: if the new pairing is there, the result is `PAIRED`.

## Before the code is sent

`PairingClient` makes a full TLS connection first. The certificate must have the pin
from the code and the exact address. There is no proxy, redirect, cookie, cloud or
other way. The address must be private, link-local or loopback, and in one exact form;
`LocalOrigin` has the rules. International names (`xn--`) are refused for now. A 201
answer can name the engine's instance. `PairingFlow` does not store that.

`ForegroundLibrary`, which the app does not use, has the same client. It stores nothing.

## Which network

`HomeNetwork` watches Wi-Fi and Ethernet. It takes the one with the most specific route
to the player, Ethernet before Wi-Fi. A name is looked up on each of these networks
separately. If a search fails in any way, that network has no address for the player.
It never uses mobile data, a VPN or the phone's default network. When the network is
lost, its connections end and the search starts again. A pairing does not move to
another network: a new run is needed.

Only one network is tried. If the player is behind a router and both Ethernet and Wi-Fi
lead only to routers, Ethernet always wins, even if only Wi-Fi reaches the player. Then
unplugging Ethernet helps.

[`android/platform`](platform/README.md) is stricter and serves another purpose. There,
the caller has already chosen one network and one numeric address. It accepts only a
direct IPv4 route in the same subnet, looks up no name, and gives up for good at the
first doubt. The app cannot work like that. The owner types an address or a name, homes
have IPv6 and more than one subnet, and phones change their network all the time. A
wrong choice of network does not reveal the code, because the pin is checked before
anything is sent.

## Permissions

The app has `INTERNET` and `ACCESS_NETWORK_STATE`. Android grants both without a
question. `android/check-app` fails if there is any other.

## Pairing again

With the same player this is possible at any time, for example to change the
permission. Nobody has to renew a pairing that is used. The old pairing stays valid until the new one is stored. It
then stays in the player's list until it ends or the owner removes it. It can be gone already. So the outcome
is `PAIRED_AGAIN`. For another player, the pairing in the app has to be removed first.
Nothing pairs again by itself.

## What is tested

- `PairingFileTest`: each state, every cut and every flipped bit of a file, failures and
  crashes at each step, the marks, and a busy key store. The key is in memory.
- `PairingClientTest` and `PairingFlowTest`: the answers of a scripted player with real
  TLS, on the JVM.
- `NetworkChoiceTest`: the choice of network and address, with made-up networks.
- `android/check-watch`: retries, cut answers, wrong addresses and cancelling.
- `android/check-player`: the code and the client against the real player.

Tried by hand on an Android 16 emulator, with an earlier state of this code: pairing over
Wi-Fi with the real player, the refusal on mobile data, starting the app again with the
stored pairing, a pairing that the player had removed, and pairing again.

Not tested:

- the Android Keystore with a locked phone, its errors, a damaged file, and deleting a key
  that is not there;
- whether each phone's file system can sync a folder, and a real loss of power;
- `HomeNetwork` with real networks, Ethernet, VPNs and Android's own limits;
- Android 12 to 15, and any real phone;
- that no backup or transfer has the file;
- an app that Android ends in the middle of a pairing.
