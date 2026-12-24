# Debian package

Serves the [binding scope](../../docs/README.md#binding-scope): the part of the product that every
item needs to run. **Not released, and not yet usable:** the engine cannot start without a music
folder and an output, and the package tells it none.

`release/debian_package.py` packs one built engine for Debian 13, arm64 or amd64. It installs
nothing and publishes nothing. The same input gives the same bytes.

| File | What it does |
| --- | --- |
| `root/` | Goes into the package as it is |
| `cassist.target` | What an administrator starts and stops. It stays when the engine becomes several services |
| `cassist-lan.socket` | systemd opens port 8443, so that new connections wait while the engine restarts |
| `cassist.service` | The engine, as user `_cassist`, without any capability |
| `cassist` | The one command for owners. `pair`, `paired`, `unpair`, `backup` and `restore` run as root, all else as `_cassist`: a decoder that a music file has taken over must never pair anybody |
| `postinst` | Makes the user, and once the folder for the key and the pairings. If that folder is missing later, the engine says so. It must not begin anew |
| `prerm`, `postrm` | `apt remove` keeps settings and pairings, `apt purge` deletes them. Music is never touched |

Ports 443 and 80 follow when the engine serves them, `Type=notify` and the watchdog when it speaks
to systemd.
