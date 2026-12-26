# Debian package

Serves the [binding scope](../../docs/README.md#binding-scope): the part of the product that every
item needs to run. **Not released, and must not be, until all
of these are true:**

- The engine starts without a music folder and an output. Today it cannot, and the package names none.
- The engine refuses whoever is not at home. The port is open on all addresses.
- The music source service has an account of its own.
- The engine knows every word that the command `cassist` names, also `pair --browser --setup`, and it
  has no `backup` and no `restore` of its own any more. Today only the command refuses these two.
- The trial on a real Debian 13 has passed with the real engine. With a stand-in it shows only units, mounts,
  modes, accounts and removal, not that the engine works with these limits.

`release/debian_package.py` packs one built engine for Debian 13, arm64 or amd64. It installs
nothing and publishes nothing. The same input gives the same bytes.

| File | What it does |
| --- | --- |
| `root/` | Goes into the package as it is |
| `cassist.target` | What an administrator starts and stops. It stays when the engine becomes several services |
| `cassist-lan.socket` | systemd opens port 8443, so that new connections wait while the engine restarts |
| `cassist.service` | The engine, as user `_cassist`, without any capability |
| `check-state` | Before each start: if the folder with the key is missing or empty, the engine does not start. It must never make a new key where there was one |
| `start` | Starts the engine so that it can change files only in Cassist's own folders, also on drives that are mounted later. Needs Landlock in the kernel. Without it Cassist runs all the same, and the log and `status` say so. The log also has the reason: `status` asks outside the service, so only the log knows a fault of the service itself. Nothing that protects the key rests on it. It never stops a change of mode, owner, times or extended attributes where the ordinary rights allow it, as where Cassist's account owns the files, such as on exFAT mounted for it |
| `cassist` | The one command for owners. `pair`, `paired` and `unpair` run as root, all else as `_cassist`: a decoder that a music file has taken over must never pair anybody |
| `postinst` | Makes the user, and once the folder for the key and the pairings, with the leave to make one key. If another program has port 8443, it says so and what to do |
| `prerm`, `postrm` | `apt remove` keeps settings and pairings, `apt purge` deletes them. Only files that Cassist makes, by name, and never through a link or in anything that is mounted in our folders. What stays is named |

Ports 443 and 80 follow when the engine serves them, `Type=notify` and the watchdog when it speaks
to systemd. It says that it is ready once it takes commands, not once port 8443 answers.
By its own limits that can take 55 seconds, so `TimeoutStartSec` becomes 90.
