# Upgrade a database

Move a PostgreSQL, MySQL or Redis database to a newer version. Havn checks first what stands in the way, takes a backup, and goes back to the old version if anything fails.

## Upgrade

1. Open **Databases** and the database. The card **Upgrade** shows the version it is on.
2. Pick the version under **Upgrade to**.
3. Press **Check first**. Havn starts an empty server of the new version beside the database and compares the two. Nothing in the database is changed and no app notices. The check says what stands in the way, or how long the database will probably not answer.
4. Press **Upgrade to 18.7**, with the version you picked, and confirm.

In the demo, [pg-booking](demo:/databases/pg-booking) uses an extension that newer versions do not have. Press **Check first** there to see what Havn says.

On the command line:

```sh
havn db:upgrade-check shop-db --to 18.7
havn db:upgrade shop-db --to 18.7 --yes
```

The first command fails if something stands in the way. The second prints each step and waits for the end. Without `--yes` it changes nothing.

You can go to any newer version Havn [offers](databases.md#kinds-and-versions), and skip versions in between. When it is done, the database's page says how long it did not answer and which backup leads back.

> [!WARNING]
> There is no downgrade. To go back, you restore the backup from before the upgrade [as a copy](database-backups.md#as-a-copy), which runs the old version again. What was written since the upgrade is not in it. That backup is kept for 14 days, like the others.

## What happens to the apps

It depends on how far apart the versions are. The time is a guess, from how much the database holds.

| Upgrade | Example | What Havn does | The apps |
|---|---|---|---|
| MySQL or Redis, last number only | 7.4.11 to 7.4.12 | The new version starts on the same files | Get errors for about 20 seconds |
| PostgreSQL, last number only | 17.11 to 17.12 | The same, and it builds indexes on text again if the new version sorts text in another way | Stopped for about 1 minute, and up to 1 more for each GiB |
| Everything else | PostgreSQL 17 to 18, MySQL 8.4 to 9.7, Redis 7.4 to 8.12 | Everything is copied into new files | Stopped for about 1 minute, and 2 more for each GiB |

Stopped apps are started again at the end. Meanwhile they cannot be started by hand, and a deploy of one of them waits.

## What it needs

The check says what is missing. This much has to be free on the server of the database:

| Upgrade | Memory | Disk |
|---|---|---|
| MySQL or Redis, last number only | 256 MiB for Redis, up to 768 MiB for MySQL | None |
| PostgreSQL, last number only | 256 MiB | As much as the database holds |
| Everything else | As much as the database has | 3 times as much as the database holds |

If Havn runs on another server than the database, part of the disk is needed there:

| Upgrade | Disk on the server of the database | Disk on Havn's server |
|---|---|---|
| PostgreSQL, last number only | As much as the database holds | As much, and 1 GiB more |
| Everything else | 2 times as much | 2 times as much, and 1 GiB more |

The upgrade is refused:

- if there is not enough room;
- if the image of the new PostgreSQL does not have an extension that the database uses. Havn runs the official images, which have PostgreSQL's own extensions and no others. Drop the extension first, if you can do without it;
- while the database is busy with something else or its server is not reporting;
- while a deploy of a linked app is running, if the upgrade stops the apps;
- for some minutes after a [change of the password](databases.md#change-the-password) in MySQL and Redis, as long as the old password still works, if everything is copied into new files.

## If it fails

The first real step is a backup, listed as **Before an upgrade**. If that fails, nothing else happens.

If a later step fails, Havn starts the old version again on its old files, starts the apps, and says why on the database's page. Nothing that was in the database is lost. The same happens if Havn itself stops in the middle and cannot go on from there.

If even the old version does not start, the state is **Does not start**. Havn tries again every 30 seconds, and the apps wait. If you cannot remove the cause, restore the backup from before the upgrade as a copy, point the apps at it and start them.

## What comes along

An upgrade on the same files changes nothing but the version. One that copies everything takes this along:

| Kind | Comes along | Make it again by hand |
|---|---|---|
| PostgreSQL | All databases, users, passwords and rights on that server; what `ALTER SYSTEM` set | Changes to `postgresql.conf` and `pg_hba.conf` |
| MySQL | The database Havn made, with its character set, routines, triggers and events | `SET PERSIST`; other databases and users made as root |
| Redis | All keys, and the users with their passwords | What `CONFIG SET` changed, which no restart keeps |

A PostgreSQL setting that the new version does not know is left out, and the database's page names it.

After an upgrade that copied everything, the old files stay on the server until the next nightly backup has worked, and for 7 days at most. They take as much disk as the database held. The database's page names the volume they are in.

## If an index could not be built again

When PostgreSQL sorts text in a new way, an index may turn out to hold a value twice that must be there only once. The upgrade is then done, but until that index is built again, queries may miss rows. The database's page names the indexes and gives the commands. Remove one of the two rows first. Then run the commands on the database's server:

```sh
docker exec havn-db-shop-db reindexdb -U shop_db -d shop_db
docker exec havn-db-shop-db psql -U shop_db -d shop_db -c 'alter database "shop_db" refresh collation version'
```

Do not use the query console for this: it ends a statement after a minute.
