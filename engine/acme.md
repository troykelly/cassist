# HTTPS: the engine's own certificate, and one for the owner's name

`acme` gets and renews a certificate for a name of the owner by
[ACME](https://www.rfc-editor.org/rfc/rfc8555). `lan_service` shows it. **What is not
connected yet:** the operations for the set-up screen, and the ports 80 and 443 in the
installer. Nothing calls `Acme::start` outside of tests.

## Two certificates on one port

| Name in the handshake | Certificate |
| --- | --- |
| None, as at `https://192.168.1.20` | The engine's own, with the key that paired devices pin |
| The owner's name | The one from ACME, with a key of its own |

- **Paired devices never see the second one.** Pairing codes name the IP address. A device
  that is given the owner's name refuses the key, on purpose.
- The own certificate is valid for 800 days, begins 7 days in the past, and is made again
  from the same key with 200 days left, also while the service runs. Home Assistant and
  the app check the dates by their own clocks. Macs refuse more than 825 days. While it
  runs, the clock must have gone on for 20 hours without a jump before that. If the clock
  jumps so far that the certificate seems to have ended, the service stops, and makes
  another one only after 10 minutes without a jump.
- **A clock before the date of the build** was never set. The present certificate is used as
  it is. If there is none, it begins at the date of the build, and is made again once the
  clock is right. Releases must set `CASSIST_BUILT` to the time of the commit, in Unix
  seconds. Without it, the date is 1 January 2026.
- **A certificate that begins later than now** was made while the clock was ahead, or the
  clock is behind now. The engine cannot tell. It makes a new one after 10 minutes without a
  jump, also after a restart, and gives no pairing code until then. The old one is kept
  beside it. If the new one seems to have ended after a jump, and the old one is valid, the
  old one is used at once.
- A certificate for the name stays in use when it has expired. The browser says so. The
  clock of the engine may be the one that is wrong.
- `LocalService::authorities` lists every `Host` that counts now. Ask for each request.

`PlainHttp` answers on the port without encryption. It sends `GET` and `HEAD` on to HTTPS,
without what follows a question mark, and refuses everything else before its body is
read. The path is not repeated either, and who asks for a name that is not ours gets no
link. It has a thread of its own, so that a flood there does not slow the listener for
paired devices. One device at home can block this port, but not HTTPS. There is no `Strict-Transport-Security`: it would take away the way past a warning
in a home whose certificate has expired. **A parent domain that demands it for all names
below it does the same:** then an expired certificate cannot be passed there. The address
with the IP number still works.

## What happens without internet

The address with the IP number always works. The name works at home only if a DNS server
that can be reached there knows it. Some routers drop public names with private
addresses. The engine cannot see that; only the browser can. So the engine never sends
anybody from the IP address to the name.

## Getting a certificate

1. Look for the zone with the owner's token, before the authority is asked for anything.
2. Order, write the proof as a TXT record, and ask the responsible DNS servers until all
   that answer have it. An answer from the memory of a resolver on the way does not
   count. If none can be asked, wait 45 seconds.
3. Let the authority check it, fetch the certificate, show it, store it, and remove the
   record.

A token that the owner leaves out stays only if the provider, its other fields, the name and
the authority are the same. So nobody can use it for another name without knowing it.

`_acme-challenge.NAME` can be a CNAME into another zone. The record is written there, and
the token needs no right for the first zone.

- **Stored before each step:** the order with its key, and the record to remove. An
  attempt can end anywhere. The next one goes on with the same order.
- **Renewal** when the authority wants it ([RFC 9773](https://www.rfc-editor.org/rfc/rfc9773)),
  otherwise with a third of the lifetime left, a little earlier for each certificate.
- **After a failure** again in 1, 10 and 100 minutes, then once a day, and for certificates
  that live only days, after a twentieth of that life. Never before the
  time that a server named, up to 8 days, also not if the owner asks for it.
- **The clock** is read again at least once an hour. Before 2026, nothing is ordered.
- **HTTP-01** works too. The authority must reach port 80 of the engine. With Let's Encrypt
  that means from the internet, which we advise against. TLS-ALPN-01 is not built.

## The address of the name

If the owner wants it, the engine writes the A or AAAA record itself, and corrects it when
its address changes. Only private addresses: 10/8, 172.16/12, 192.168/16 and fd00::/8.

- It remembers the number and the value of what it wrote, and removes only that. A record
  of somebody else is never changed. It is shown as `conflict`.
- Removing the name, another name, or turning this off removes the record too. The token is
  kept so long. If the provider refuses six times, or refuses the token and nobody can
  enter a new one, the record is listed in `leftBehind`, for the owner to delete. An outage
  does not count as a refusal.
- If the computer has no private address any more, the record is removed: the old address
  may belong to another device soon.

## Secrets

`web.json` holds the token and all keys, with the mode 0600, in the folder that `Parts`
names. It is not in a backup of the player. Answers, errors and `Debug` never hold a
secret or any text that a server sent, except the value of a `conflict`, which can only
be an address or a name. After `remove`, the token stays until the last
record is gone or left behind. A key that is pasted with a root certificate is not kept.

**A token of Cloudflare cannot be limited to one record,**
[only to a zone](https://developers.cloudflare.com/fundamentals/api/how-to/create-via-api/).
It needs "DNS Write". `Provider::warning` says what it could do in the wrong hands.

## Another DNS provider

One file in `src/acme/provider` with a `Kind` in it, its `mod` line, and one entry in `KINDS`. It lists, adds
and removes records, and names its fields for the screen.

## Tests

`cargo test -p cassist-engine acme` uses a synthetic authority, DNS and Cloudflare on this
computer. It ends an attempt at every single request and save, and starts again.
`CASSIST_PEBBLE=PROGRAM cargo test -p cassist-engine pebble -- --ignored` does the same
with [Pebble](https://github.com/letsencrypt/pebble), which shares no code with ours.

## Cost

| | Without a name | With a certificate |
| --- | --- | --- |
| Threads | one that sleeps | the same |
| Wake-ups | none, not even a timer | one an hour, because the clock can jump |
| Requests | none | at most 8 a day (counted by a test) |
| Writes to disk | none | none on a day without news (counted by a test) |
| A handshake at the IP address | one lock and one comparison more | the same |

The service looks at its own certificate once a day. While the clock was never set, the
list of pairings is saved once an hour instead of once a day. Nothing here touches the sound. Not
measured: memory, and the size of the program.

## Known gaps

- Removing the name and setting it again forgets a wait that the authority asked for.
- If the clock is more than 7 days ahead when the engine's own certificate is made or
  renewed at a start, others refuse it until 10 minutes after the clock is right. Home
  Assistant may have stopped by then, until a person acts. If the clock was more than 23 days
  ahead, the list of pairings keeps that time, and `clock_behind` stays: see `lan.md`.
- A clock that is corrected very slowly, without a jump, cannot be noticed.
- If a clock was years ahead once, and later jumps to that same time again, the certificate
  from then is used at once. Devices refuse it until 10 minutes after the clock is right.
- While a clock was never set, a pairing that ended while the computer was off works again.
  It is refused within a second once the clock is right.

**Not tested:** a real authority, a real Cloudflare account, and a real router.
