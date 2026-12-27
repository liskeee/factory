# factory

Software Factory, native version.

## Installation

The factory is built in a checkout of this repository, on Rust 1.100.0, and installs itself from that build:

```
cargo build --release --locked
target/release/factory install --from target/release
```

Run the installation in a login shell. The two services get its `PATH`, and find `git`, `gh`, `mise` and `curl` by it.

It places the three programs in `~/.local/share/factory/components/`, the link `~/.local/bin/factory` and two services of the user, `factory-engine.service` and `factory-executor.service`. It needs no administrator and starts nothing. The first command that needs the engine starts it, and the engine starts the executor. `factory engine autostart on` and `factory executor autostart on` start them at login too.

`factory executor start` and then `factory check` tell what the machine still lacks.

With `FACTORY_INSTANCE=<name>` in front, the installation and every later command are those of a separate factory with a store, a state and services of its own, `factory-<name>-engine.service` and `factory-<name>-executor.service`. It gets no link: run `~/.local/share/factory-<name>/components/factory`.

## An update

Build the new version first. An update keeps no earlier build, a newer engine may raise the format of the store, which the older engine then refuses to read, and no command makes a backup by itself. So keep the directory of the build that is installed, since `target/release` holds the last build alone, and make a backup, while works may still walk. Then:

```
factory backup <file>
factory engine stop --wait
factory executor stop --wait
target/release/factory install --from target/release
factory executor resume
factory engine start
```

Both stops wait until the running sessions have ended, however long that takes. `factory engine interrupt` ends the sessions at once, and each of their steps then starts fresh. No work is lost: each one goes on where it stood. The executor takes no work from its stop until `factory executor resume`.

Each build is installed by its own `factory`: that program writes the units of its services, and the one that is installed already would write those of the other build.

`factory update cli --from target/release` replaces the command alone, at any time. An engine or an executor of another version then refuses every command but its status and its stop.

## The way back of an update

The way back is the older build and the backup made before the update:

```
factory engine stop --wait
factory executor stop --wait
<directory of the older build>/factory install --from <directory of the older build>
factory restore <file>
factory executor resume
factory engine start
```

After the restore the works stand as they stood at the backup. Each step that was ready or in progress then is stopped, and goes on with `factory work retry <work>`. What the factory did after the backup the restored store does not know: `factory status` names the files of such works on the machine, and their branches and pull requests on the hosting, and leaves them to you. The store of the newer build is not deleted: `factory restore` names the directory that holds it.

Without the restore the older engine starts on the store as the newer one left it, unless the update raised the format. Then it ends, changes nothing and says which format the store has and which one it reads.

## Settings and logs of the services

Each installation writes both units again. What you change belongs in a file beside them, which no installation touches: `systemctl --user edit factory-executor.service` opens it, and the next start of the program reads it. Leave `KillMode=mixed` as it is, since it ends what an executor that crashed has left.

The engine reads its two settings, `FACTORY_POLL_SECONDS` and `FACTORY_CHECKS_SECONDS`, from `~/.config/factory/engine.env` as it starts.

```
journalctl --user -u factory-engine.service
journalctl --user -u factory-executor.service
```

A program that crashes is started again after a second, at most three times within ten minutes. After that the executor stays down until `factory executor start`. The engine stays down until `factory engine start`, or until the first command that needs it once the ten minutes are over.

## Removal by hand

No command removes the factory. With the default directories:

```
factory engine stop --wait
factory executor stop --wait
factory engine autostart off
factory executor autostart off
rm -r ~/.config/systemd/user/factory-engine.service* ~/.config/systemd/user/factory-executor.service*
systemctl --user daemon-reload
rm ~/.local/bin/factory
rm -r ~/.local/share/factory/components
```

The store in `~/.local/share/factory`, the state in `~/.local/state/factory` and the settings in `~/.config/factory` stay. A later installation goes on with them, after `factory executor resume`. Delete them only where no work is to be kept.
