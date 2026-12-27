# Back up and restore volumes

Copy the files of a volume every night or when you ask for it, download them, and put them back.

Every [volume](volumes.md) is backed up each night at 03:10, in the time zone set for Havn, and each backup is kept for 14 days. You have to switch nothing on. But until you name [a backup target on another server](backup-targets.md), all backups are on the disk of Havn's server, and are lost if that disk fails.

## Look at the backups

Each volume has a page ([one in the demo](demo:/volumes/reports-var-cache-reports)). Go to the app, tab **Scaling and health**, press **Actions** beside the volume, then **Backups**. Or open it from **Databases**, where the card **Volumes of apps** lists every volume, also deleted ones that still have backups.

![The page of a volume: its nightly backups, each with a menu of actions, and how they are made and kept.](../pictures/volume.png)

```sh
havn volumes:backups                                  # every volume with its newest backup
havn volumes:backups shop-var-lib-shop-6b26a988       # all backups of one
```

The commands below ask for the name of the volume, which `havn volumes:list shop` prints too. To download or restore a backup, give its number from this list.

## Back up now

On the page of the volume, press **Back up now**. Or:

```sh
havn volumes:backup shop-var-lib-shop-6b26a988
```

Do this before a change that could damage the files. The command does not wait for the end: `havn volumes:backups` with the name of the volume says how far the backup is, and how it ended. That goes for a restore too.

## Pause the app for files that belong together

A backup reads one file after the other while the app goes on. That is fine for uploads and other files that are written once. But a file that the app is changing at that moment can be half old and half new in the backup. An SQLite database or a search index may then be of no use.

For those, switch on **Pause the app while copying** on the page of the volume. Or:

```sh
havn volumes:pause-on shop-var-lib-shop-6b26a988      # volumes:pause-off ends it
```

The whole app, not only the process, is then stopped for as long as the copy takes, at each backup and every night. Visitors get an error meanwhile, nobody can start the app, and a deploy of it waits. Afterwards it starts again by itself. If an app has two such volumes, one waits for the other.

If the app has not stopped five minutes after its own [time to stop](health-checks.md#time-to-stop), there is no backup, and the app goes on.

## Download a backup

Press **Actions** beside it, then **Download**. Or:

```sh
havn volumes:download shop-var-lib-shop-6b26a988 --backup 12
havn volumes:download shop-var-lib-shop-6b26a988 --backup 12 --to shop-files.tar.gz
```

You get a `.tar.gz` file, by default with the name of the volume and the number. If the backup is only at [the backup target](#what-is-in-a-backup-and-where-it-is), Havn fetches it first. The web UI then asks you to press **Download** again in a moment.

## Restore a backup

Press **Actions** beside the backup, then **Restore**, and choose where to.

### Into a new volume

This changes nothing that is there, so use it to look for a file or to try a backup.

1. Choose **Into a new volume**.
2. Choose the **App** and the **Process** that get it. Under **Appears at**, type the folder where the process is to find it, such as `/old`.
3. Press **Make the new volume**. Once all files are on it, it is a volume of the app.
4. Restart the process, which sees it from then on.

```sh
havn volumes:restore shop-var-lib-shop-6b26a988 --backup 12 --mount /old
havn ps:restart shop web
```

`--app` and `--process` give it to another app or process. As for every new volume, the app has to be running. A backup of a volume that was deleted can be restored in the same way for 30 days.

### Over a volume

This makes a volume hold what is in the backup, and nothing else.

1. Choose **Over a volume** and the **Volume**: the same one or another.
2. Press **Restore over it**, type the name of the volume, and press **Replace what is on it**.

```sh
havn volumes:restore shop-var-lib-shop-6b26a988 --backup 12 --over shop-var-lib-shop-6b26a988 --yes
```

> [!WARNING]
> A file that is not in the backup is gone from the volume afterwards. The app is stopped until the restore is done.

Havn goes through these steps:

1. It fetches the backup, if it has to, and reads it to the end. If the file is damaged, nothing is changed.
2. It stops the app.
3. It backs up what is on the volume now. This is the **Safety, before a restore** backup in the list: restore that one to take the restore back.
4. It puts the files on the volume.
5. It starts the app again, if it ran before.

If the server of the volume goes away during the fourth step, the restore waits for it. If the step fails, Havn puts back what was there. If that fails too, the volume is **Not whole**: the app stays stopped and cannot be started or deployed until a backup is restored over the volume. It never runs on half of its files.

A deploy that you start meanwhile waits for the restore to end. A restore is refused while a deploy of the app is running, and when there is no room for the backup in the third step.

## Stop the nightly backups

New volumes are backed up every night. For one that holds only a cache, switch off **Nightly backups** on its page. Or:

```sh
havn volumes:nightly-off shop-var-lib-shop-6b26a988 --yes
havn volumes:nightly-on shop-var-lib-shop-6b26a988
```

The backups it has are deleted after 14 days, except the newest finished one, which stays however old it is.

## Why a volume was not backed up

If the last backup of a volume was not taken, the list says why, and the alert **Backups failing** is raised unless its nightly backups are off. The earlier backups are still there. Correct the cause and press **Back up now**, or wait for the next night.

| Cause | What to do |
|---|---|
| Too little room | Backups are made on the disk of Havn's [data directory](data-directory.md). It needs as much free room as the volume holds. Free some disk: see [Servers and containers](fleet.md#free-disk-space) |
| The image of the app is gone | Havn reads the files through a container of that image, which it makes and never starts. Deploy the app again |
| The server is not reporting | See [Add and remove servers](servers.md#deal-with-a-server-that-is-silent) |
| The volume is gone from the server | Havn does not take an empty volume for a backup. [Restore an earlier one](#over-a-volume) over it |
| It could not begin all day | With **Pause the app while copying**, the copy waits for a deploy of the app to end. It is given up when the next night comes |

A volume that no container has had open yet is left out without an alert: there is nothing on it.

## What is in a backup, and where it is

A backup holds every file and folder, with owners, modes, times and links. Access lists (ACLs), extended attributes and sockets are not in it. Havn reads each backup through to its end when it is taken, and again before it is restored.

It is made in Havn's data directory, also when the volume is on another server. What happens next depends on whether you have set a [backup target](backup-targets.md):

- **Without one**, all backups stay on Havn's server.
- **With one**, every backup is copied there, as `volumes/<volume>/<number>.tar.gz`. Then only the newest stays on Havn's server. An older one is fetched when you want it, which needs room for it on Havn's disk, and is deleted there again afterwards.

If you change to another target, backups that are only at the old one leave Havn's list. The page **Databases** says how many before you save.

The backups of volumes are not in [Havn's own backup](backup-havn.md), because they can be large. After you [restore Havn on a new server](restore-havn.md), the volumes are empty, and their backups can only come from the backup target. Restore them before you have that Havn [take over](restore-havn.md#have-it-take-over): it deletes no backup until then.
