# Debian package

Serves the [binding scope](../../docs/README.md#binding-scope): the part of the product that every
item needs to run. **Not released, and must not be, until all
of these are true:**

- First boot can accept local diagnostics without a music folder or an output. Browser setup
  and playback still need a configured engine; the package cannot offer them yet.
- The engine refuses whoever is not at home. The port is open on all addresses.
- The music source service has an account of its own.
- The engine knows every word that the command `cassist` passes on to it, also `pair --browser --setup`,
  which its help does not name while first boot cannot offer it.
- The trial on a real Debian 13 has passed with the real engine. With a stand-in it shows only units, mounts,
  modes, accounts and removal, not that the engine works with these limits.

`release/debian_package.py` packs one built engine for Debian 13, arm64 or amd64. It installs
nothing and publishes nothing. The same input gives the same bytes.

| File | What it does |
| --- | --- |
| `root/` | Goes into the package as it is |
| `cassist.target` | What an administrator starts and stops. It stays when the engine becomes several services |
| `cassist-lan.socket` | Retained for future LAN activation. The package does not start it automatically |
| `cassist.service` | Runs `player serve --unconfigured` as `_cassist`, without capabilities. No decoder, output, LAN listener or identity initialization |
| `check-state` | Before each start: if the folder with the key is missing or empty, the engine does not start. It must never make a new key where there was one |
| `start` | Starts the engine so that it can change files only in Cassist's own folders, also on drives that are mounted later. Needs Landlock in the kernel. Without it Cassist runs all the same, and the log and `status` say so. The log also has the reason: `status` asks outside the service, so only the log knows a fault of the service itself. Nothing that protects the key rests on it. It never stops a change of mode, owner, times or extended attributes where the ordinary rights allow it, as where Cassist's account owns the files, such as on exFAT mounted for it |
| `cassist` | The one command for owners. `pair`, `paired` and `unpair` run as root, all else as `_cassist`: a decoder that a music file has taken over must never pair anybody |
| `postinst` | Makes the user and first-install state directory with permission for a future key. On upgrade it asks `deb-systemd-invoke` to stop the old LAN socket, respecting local policy |
| `prerm`, `postrm` | `apt remove` keeps settings and pairings, `apt purge` deletes them. Only files that Cassist makes, by name, and never through a link or in anything that is mounted in our folders. What stays is named |

On first boot, use `sudo cassist status` to check local diagnostics. A `not_configured`
reply has a nonzero exit status: the engine answered, but browser setup, pairing and playback
are unavailable. This does not signal playback or systemd readiness. Ordinary `player serve` still
requires valid playback options. The existing key and state protections remain in force.

Ports 443 and 80 follow when the engine serves them, `Type=notify` and the watchdog when it speaks
to systemd. It says that it is ready once it takes commands, not once port 8443 answers.
By its own limits that can take 55 seconds, so `TimeoutStartSec` becomes 90.
