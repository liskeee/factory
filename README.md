# factory

Software Factory, native version.

## The way back of an update

An update keeps no earlier build, and a newer engine may raise the format of the store, which the older engine then refuses to read. No command makes a backup by itself. So make one before the update, while works may still walk, and keep the directory of the build that is installed: `target/release` holds the last build alone.

Each build is installed by its own `factory`, as below: that program writes the units of its services, and the one that is installed already would write those of the other build.

```
factory backup <file>
factory engine stop --wait
factory executor stop --wait
<directory of the new build>/factory install --from <directory of the new build>
factory executor resume
factory engine start
```

The way back is the older build and that backup:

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
