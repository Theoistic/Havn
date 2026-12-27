# Databases

Create PostgreSQL, MySQL and Redis databases on your own servers and link them to apps. Havn runs each one in a container of its own, gives its address to the apps that use it, and backs it up every night.

## Create a database

1. Open **Databases** and press **New database**.
2. Pick the **Kind** and the **Version**. The newest version is offered first. A database can be upgraded later, never downgraded.
3. Type a **Name**, such as `shop-db`. It is part of the address apps connect to and cannot be changed later.
4. Set **Memory, in MiB** and **Disk, in GiB**, and pick the **Server** that holds the data. The data stays on that server: a database cannot be moved to another one.
5. Under **Link to an app**, pick the app that is to use it, or leave **No app for now**.
6. Leave **Back it up every night at 03:10** on, and press **Create database**.

![The form for a new database, beside a list of the servers that can take it.](../pictures/new-database.png)

The database's page then shows each step. With nightly backups on, one of them is a first backup. At the end the linked app gets the address in a [variable](#link-an-app) and is restarted.

This takes about 15 seconds, and longer if the server has to download the image first. If the database has not started after 5 minutes, its page says why. Havn keeps trying to start it until you delete it. Once it runs after all, link the app yourself.

If the database is for a program such as WordPress, [the marketplace](marketplace.md) makes both in one go. It also has databases that Havn does not look after itself, such as Meilisearch for search.

The command line cannot create or change a database. It lists them, and it can [back them up, restore them](database-backups.md) and [upgrade them](database-upgrades.md):

```sh
havn db:list    # each with its kind and version, its newest backup, its last restore test, and where the backup was copied to
```

### Kinds and versions

| Kind | Versions offered | Port | Variable in the app |
|---|---|---|---|
| PostgreSQL | 18.7, 17.12, 16.16, 15.20 | 5432 | `DATABASE_URL` |
| MySQL | 9.7.4, 8.4.13 | 3306 | `DATABASE_URL` |
| Redis | 8.12.2, 7.4.12 | 6379 | `REDIS_URL` |

Havn runs the official images, `postgres`, `mysql` and `redis`. A database on a version that is no longer offered keeps running and being backed up, and can be [upgraded](database-upgrades.md).

### Names, memory and disk

- A name has at most 30 lower-case letters, digits and dashes. It starts with a letter and does not end with a dash. The name of a deleted database is free again once its last backup is gone.
- Memory is a limit, from 256 to 65,536 MiB. All of it counts as taken on the server from the start.
- Disk, from 1 to 2,000 GiB, is not a limit. The page warns you when the database holds 90% of it. Nothing stops the database from growing further, until the disk of its server is full.

A database needs a Linux server that has the memory and the disk free. **Where it can live** beside the form says what a server lacks.

## Link an app

On the database's page, under **Apps using it**, pick the app and press **Link**. The app gets the address in a variable and is restarted. `DATABASE_URL` looks like this:

```text
postgres://shop_db:PASSWORD@shop-db.db.havn.internal:5432/shop_db
```

A MySQL address starts with `mysql://`. For a Redis called `shop-cache`, `REDIS_URL` is `redis://default:PASSWORD@shop-cache.db.havn.internal:6379/0`. [Havn manages the variable](variables.md#variables-that-havn-sets): it is a secret, and it changes by itself when the password does.

An app has one `DATABASE_URL` and one `REDIS_URL`, so it can use one PostgreSQL or MySQL database and one Redis. Linking a second one of the same sort is refused until you unlink the first. Several apps can use the same database.

An app runs on the server of its databases, because a database can only be reached from its own server. Havn refuses a link when the app has a volume or another database on a different server.

**Unlink** takes the variable away and restarts the app without it. The database and its data stay.

### If an app was not restarted

The restart works like [a deploy](deploys.md#the-steps): the new containers start beside the old ones, unless the app [stops the old containers first](deploys.md#stop-the-old-containers-first). If no server has room for both, the app shows **Deploy failed** and runs on without the change. Then [stop the app and start it again](apps.md#stop-and-start-an-app): that gives it the change and needs no extra room.

If a deploy of the app is under way, the restart follows when it has ended. [Freeze windows and the approval of a second admin](rules.md) do not hold it up.

## Connect to it

The card **Connecting** on the database's page has the host, the port, the user, the name of the database and the address. **Show the password** shows the password to you alone, for half a minute, and writes to the [audit log](audit-log.md) that you looked.

The user and the database inside have the name of the database, with underscores for dashes: `shop_db` for `shop-db`. If the name starts with `pg-`, `mysql-` or `redis-`, that part is left out: `pg-shop` has the user `shop`. In PostgreSQL this user is a superuser of its own server, so an app can install the extensions the image has.

A database has no address on the internet, and no port of it is opened on the server. Only the linked apps reach it, with their jobs and one-off commands, over a private Docker network such as `havn-db-shop-db`. Do not count on that network alone to keep other apps out: see [Security](security.md#what-access-to-docker-means).

To work in the database by hand:

- use the [query console](query-console.md) for PostgreSQL and MySQL;
- run a client such as `psql` or `redis-cli` as a [one-off command](jobs.md#run-a-command-once) of a linked app, if the app's image has it.

## Change the password

Press **Change the password** on the database's page. The linked apps get the new one and restart. If one could not be restarted, for example because there was [no room for it](#if-an-app-was-not-restarted), the database's page names it and says why. It has the old password until it is deployed again, or stopped and started.

- **MySQL and Redis** accept the old password for 10 more minutes, so running containers go on working until they are replaced.
- **PostgreSQL** has one password for each user, so the old one stops at once. Connections that are open stay open, but an app cannot open new ones until it has restarted.

## Give it more memory or disk

Under **Limits**, press **Change limits**, type the new numbers and press **Save limits**.

- **Disk** applies at once. It cannot be set lower than what the database holds.
- **Memory** restarts the database. It does not answer for some seconds, and the apps get errors for that long. If it does not run with the new limit, Havn puts the old one back and says so.

## Delete a database

Press **Delete this database** and type its name. If apps are still linked, unlink them first, or switch on that they may break: they then lose the variable and restart without it.

> [!WARNING]
> The data is gone at once, and there is no undo. Finished backups are kept for 30 more days, but Havn cannot make the database again from them. You would load the file into a new database yourself, with the tools of PostgreSQL, MySQL or Redis.

**Databases** lists such backups under **Deleted, backups still kept**, with the day they are deleted. The files are in the folder `backups/shop-db` of [the data directory](data-directory.md), or on the server that [backups are copied to](backup-targets.md). To keep one, copy it before that day.

## When something is wrong

- **One thing at a time.** While Havn works on a database, for example on a backup, a restore or a new password, other changes to it are refused with a sentence that says what is going on.
- **It stopped by itself.** Havn looks every 10 seconds, and starts a database that does not run.
- **Its server does not answer.** The state is **Unknown**. The database may well be running, but Havn cannot check it or back it up. Nightly backups of that time are listed as missed.
- **Data lost.** This is the state when a server joined again without its old disk. Havn does not put an empty database in its place. Press **Restore the newest backup** to get a copy, [point the apps at the copy](database-backups.md#as-a-copy), and delete the lost one.
- **The name belongs to another Havn**, or to one that was on the server before. Two installations can share one Docker, but not a database name. The message names the container or volume that is in the way, and the command that removes it.

The [demo](demo:/databases) has five databases to look at, among them [one that two apps share](demo:/databases/redis-cache).
