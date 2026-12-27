# Back up and restore databases

Back up databases every night, check that the backups can be restored, and bring one back as a copy or over the live data.

## Back up every night

A database is backed up at 03:10 every night, in [the time zone of the installation](settings.md#time-zone), unless you switched that off. The database goes on working meanwhile. If Havn was not running at 03:10, it makes up for the night when it starts.

The switch **Nightly backups** is on the database's page, in the card **Backups**. With it off, Havn only makes the backups you ask for and those before an upgrade or a restore.

Each backup is a whole dump of the database at one moment: `pg_dump` for PostgreSQL, `mysqldump` for MySQL, a snapshot for Redis. Nothing is kept of the changes between two backups, so you can go back to the moment of a backup, but not to one in between.

## Back up now

Press **Back up now** on the database's page, for example before a risky migration. Or:

```sh
havn db:backup shop-db     # starts it and does not wait
havn db:backups shop-db    # how far it is, and each backup with its size
havn db:list               # every database with its newest backup
```

## Where backups are kept

Backups are files in the folder `backups` of [the data directory](data-directory.md), on the server Havn runs on, also those of databases on other servers. They are kept for 14 days. The newest one that worked stays, however old it is.

If that disk is lost, the backups are lost with it. So let Havn copy each one to another server: open **Databases** and press **Set where backups go**. [Backup targets](backup-targets.md) says what to fill in. Copies are kept for 14 days too. Until a backup is copied, it says **not copied yet**.

Without such a target, all backups of databases are part of each of [Havn's own backups](backup-havn.md), which are made every hour. The place for those then needs room for them many times over.

## Check that backups work

The [alert](alerts.md) **Backups failing** is raised when the last backup of a database was not taken, when its last restore test failed, and when backups cannot be copied to another server. For a database whose nightly backups are off, a backup that fails raises none.

A backup that did not work is in the list on the database's page, with the reason. It is **Failed** if the dump broke off, and **Missed** if it could not even be started, for example because the database's server was not reporting.

Every Sunday, with the nightly backups, Havn also tests a restore: it puts the newest finished backup of each database, usually that of the night before, into a throwaway copy. The copy has to start, take the data and answer a query. Then it is deleted. While it runs, it may use as much memory as the database.

To do it at any time, press **Test a restore now** on the database's page, or:

```sh
havn db:restore-test shop-db    # starts it and does not wait
havn db:backups shop-db         # says how it ended
```

**Databases** shows the last result of every database under **Restore tests**, and so does `havn db:list`. If a test failed, do not count on the backups from that one on until a test passes.

## Restore a backup

On the database's page, under **Restore from backup**, pick one of the **Completed backups**. Then choose what becomes of it.

### As a copy

**As a copy beside it** is the safe way: nothing happens to the database you have. Press **Restore as a copy**, or:

```sh
havn db:restore shop-db --backup 12
```

The number is the one that `havn db:backups` lists. Havn makes a new database, `shop-db-restored`, with the same memory and disk limits, on the version the backup was taken on. It goes on another server if the first has no room, and is refused if none has. Look into it with the [query console](query-console.md). Then you can:

- copy the rows you need back into the database by hand;
- let the app use the copy from now on: press **Point shop at this copy** on the copy's page. The app is [restarted](databases.md#link-an-app) with the new address. What it wrote to the old database since the backup is not in the copy.

The copy is a database like any other and takes memory and disk. Delete the one you no longer need. If you keep the copy, switch its nightly backups on: they are off at first.

### Over the live data

> [!WARNING]
> The backup takes the place of what the database holds now. The apps that use it are stopped until the restore has ended.

Choose **Over the live data**, press **Restore over the live data** and type the name of the database. Or:

```sh
havn db:restore shop-db --backup 12 --over-live --yes    # starts it and does not wait
```

Havn does this, one step after the other:

1. It fetches the backup, if that is only at the backup target, and checks that it came in full. The apps still run.
2. It stops the linked apps.
3. It takes a safety backup of what the database holds now. If that fails, nothing is changed.
4. It puts the backup into the database.
5. It starts the database and the apps.

To undo the restore, restore the safety backup the same way. It is in the list as **Safety, before a restore**.

Afterwards the database holds what is in the backup, and nothing else: what was made since, such as new tables, is gone. Users and settings of the database's server stay as they are, but for one thing: in PostgreSQL a user that owns an event trigger in the backup is a superuser afterwards.

A linked app cannot be started while this goes on, and a deploy of it waits. The restore is refused while a deploy of a linked app is running or a backup is being taken.

Whoever is still connected to the database, such as a tool on your computer, is disconnected.

If the restore breaks off, the database keeps what it held. In PostgreSQL the backup is first loaded beside the database, takes its place once all of it is there, and the old one is deleted only when the restore is done. So the disk needs room for both. If less than 1 GiB would be left on it, the restore breaks off. For MySQL and Redis, Havn restores the safety backup. If that fails too, the apps stay stopped, so that they do not run on half of their data. Deploys that waited then fail and say why. Once the cause is gone, restore the safety backup: the apps start again when that has worked.

If the state of the database is **Cannot go on**, Havn could not write down how far the restore is, for example because the disk of its data directory is full. Make some room there. The restore then goes on by itself, and the linked apps stay stopped until it is done.

A PostgreSQL database that subscribes to another one (`CREATE SUBSCRIPTION`) cannot be restored over: drop the subscription first. A restore does not bring subscriptions back, nor logical replication slots.

### Users in PostgreSQL

A backup holds the one database Havn made. Other databases that you made on its server are not in it, and neither are other users with their passwords. Who owns what, and who may do what, is restored. If one of the users this names is missing, as in a new copy, Havn makes it again without a password, and as a superuser if an event trigger belongs to it, because PostgreSQL asks for that. It cannot sign in until you give it one, in the [query console](query-console.md#change-data) with **Allow changing data** on:

```text
alter role reader login password 'a new password';
```

## Download a backup

Press **Download** beside a backup. The link works once, for 2 minutes. Or:

```sh
havn db:download shop-db --backup 12                    # writes shop-db-12.dump into this folder
havn db:download shop-db --backup 12 --to shop.dump
```

A backup that is only at the backup target is fetched first. The command waits for that. In the web UI, press **Download** again after a moment. The command does not write over a file that exists.

The file is in the database's own format, so its own tools read it: `pg_restore`, the `mysql` client, or a Redis server that starts with it. It is not encrypted.

## After losing a server

- **The server of a database** is gone for good, or came back without its disk: restore the newest backup as a copy, point the apps at it, and delete the lost database. See [Databases](databases.md#when-something-is-wrong).
- **The server Havn runs on** is gone: see [Restore Havn](restore-havn.md). Afterwards the databases of that server are there but empty, and you restore each from its backups.

The [demo](demo:/databases/pg-shop) shows a database with a restore test that failed. It also offers to restore to any moment between two backups, which a real Havn does not.
