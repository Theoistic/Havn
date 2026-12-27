# What Havn keeps on disk

The files of the data directory, what is in them, and which to keep safe.

Havn needs no database for itself. Everything it knows is in one folder on the server it runs on, the data directory:

- `/var/lib/havn` if you installed it with [the installer](install.md);
- otherwise `havn-data`, in the folder where Havn was started.

`data_dir` in the [settings](settings.md) names another folder, and `--data-dir` or the variable `HAVN_DATA_DIR` wins over that. Havn makes the folder if it is missing. On Linux only the user that Havn runs as can open it.

## Which files matter

**`havn.key`** opens every secret that Havn stores, and the backups of Havn itself. It is not in any backup, and nobody can make it again. [Keep a copy of it](backup-havn.md#store-a-copy-of-the-encryption-key) somewhere else.

**`state.json`** is what Havn knows: apps, releases, settings, people. Without it Havn begins as an empty installation, while the containers of your apps go on running. It is in the [backup of Havn itself](backup-havn.md), which is made every hour once you have said where to.

The data of your apps is mostly not here. Databases and volumes live [in Docker](#what-is-in-docker), and this folder has only their backups.

## What is in it

| Name | What it is | In Havn's own backup |
|---|---|---|
| `state.json` | Everything Havn knows, with secrets encrypted | Yes |
| `havn.key` | The encryption key, and the keys before it | No |
| `audit.jsonl` | The [audit log](audit-log.md), one JSON entry on each line | Yes |
| `metrics` | What each container used, up to 13 months back. It goes when the container does | Yes |
| `process-history.json` | What the [advisor](advisor.md) reckons with, 31 days | Yes |
| `logs` | The [log lines](logs.md) of the last 14 days, a folder for each app and a file for each day | Yes |
| `backups` | [Backups of databases](database-backups.md), a folder for each database | Those that are not at the [backup target](backup-targets.md) yet |
| `volumes` | [Backups of volumes](volume-backups.md), a folder for each volume | No |
| `storage` | The [buckets](object-storage.md) with all their files | No |
| `git` | The code that was [pushed to Havn](git-push.md) | No |
| `before-update` | The state from before the last [update](updates.md) | No |
| `passing` | Files on their way to or from another server | No |
| `restored.json` | Which backup the folder was [restored](restore-havn.md) from. Havn takes it away when it first starts | No |
| `havn.lock` | An empty file that Havn holds while it runs | No |

Some of these appear only when they are needed. A name that ends in `.partial` is a file that Havn is still writing.

Backups of databases and volumes and the files in buckets are not encrypted. Whoever can read the folder can read them.

## What takes the space

- `storage` is as large as your buckets. You can [limit a bucket](object-storage.md#limit-its-size).
- `backups` and `volumes` hold the backups of 14 days, and those of a deleted database or volume for 30. Each backup holds everything again.
- `logs` holds 2 GiB at most. When that is reached, the oldest days go first. Neither that nor the 14 days can be changed.
- `git` holds every commit that was pushed.

Images and what is left of builds are in Docker's own folder, and Havn [cleans them up](fleet.md#free-disk-space). It does not delete any of the above to make room.

Havn [warns you](alerts.md) before the disk is full. If it cannot write `state.json` any more, it says so on its pages. Do not restart it then: ["Changes are unsaved"](troubleshooting.md#changes-are-unsaved) says what to do.

## Handle it with care

- Do not change files while Havn runs. It would write over them, or miss what you did.
- Only one Havn can use the folder. A second one refuses to start: "another Havn runs on the data directory".
- To copy the folder by hand, stop Havn first. The apps' containers go on running, but [nobody reaches them](what-is-havn.md#what-runs-where) meanwhile.
- A newer Havn may write a state that an older one cannot read. [Go back to the version before](updates.md#go-back-to-the-version-before) says how that is done all the same.

If `havn.key` is missing and the state has secrets in it, Havn does not start. It says "the key file … is missing" and changes nothing. Put your copy of the key in its place, under the name `havn.key`, and start Havn again. A copy that Windows PowerShell saved in UTF-16 works too.

To begin again from nothing, delete your apps and databases in Havn, stop it, and delete the folder.

## What is in Docker

Docker keeps these on the server where the container runs. They are in no backup of Havn itself, only in the backups of the database or volume.

| Name in Docker | What it is |
|---|---|
| Volume `havn-db-<name>` | The live data of a database. After an [upgrade](database-upgrades.md) the version and a number follow the name. |
| Volume `havn-vol-<volume>` | The live data of an app's volume |
| Volume `havn-scanner` | The [image scanner](image-scanning.md) and its list of known holes |
| Image `registry.havn.internal/<app>:…` | An image that Havn built. The name leads to no registry. |
| Network `havn-db-<name>` | The private network between a database and the apps linked to it |

Commands such as `docker volume prune --all` and `docker image prune --all` delete these while no container uses them, for example while an app is stopped. Clean up a server [from Havn](fleet.md) instead.

## On other servers

A [server that joined](servers.md) keeps one file that matters, `/var/lib/havn-agent/server.json`. It is what the agent signs in to Havn with. Only root can read it. If it is lost, let the server join again.
