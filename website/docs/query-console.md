# The query console

Look at the data of a PostgreSQL or MySQL database from the web UI, and change it when you have to. The console only reads until you say otherwise.

## Run a query

1. Open **Databases** and the database.
2. Under **SQL console**, type one statement into **Query**, such as `select count(*) from orders`.
3. Press **Run**.

The answer is a table with the first 100 rows. If there are more, the console says how many there are in all: use `LIMIT` and `WHERE` to see others. A value is shown up to 2,000 characters. An answer of more than 16 MiB is not shown at all.

A query may take one minute. After that PostgreSQL ends it, and nothing it did is kept. MySQL ends only a `SELECT`: a change that takes longer may still go on after Havn has given up waiting, which it does after 90 seconds.

Only you see the answer. Havn keeps it in memory for a day at most and never writes it to disk. The query itself goes into the [audit log](audit-log.md), with your name and its first 120 characters, so do not type secrets into it.

The command line has no command for this. An AI agent can run queries that only read, if its token has full scope: see [AI agents](ai-agents.md).

## What reading allows

As long as **Allow changing data** is off, a query runs in a transaction that the database itself keeps from writing. Havn also looks at the statement first, and refuses what cannot be a query: "This session only reads. Switch on writing to run DELETE."

- One statement at a time. A semicolon at its end is fine, one inside it is not, even in a text.
- In PostgreSQL it starts with `SELECT`, `WITH`, `TABLE`, `VALUES`, `SHOW` or `EXPLAIN`.
- In MySQL it does not start with a comment, and holds no backslash and not the word `DELIMITER`.

In PostgreSQL the reading console may read every table, but it is no superuser. It signs in as the user `havn-reader`, which Havn makes there the first time and which has no password, so nothing can sign in as it from outside. A name without a schema means the same table as for the database's own user. Tables with row-level security, and functions that need a superuser, give an error. Switch on writing to use them.

## Change data

> [!WARNING]
> Changes are made in the live database, and the only way to undo them is to [restore a backup](database-backups.md). Press **Back up now** on the same page first.

Press **Allow changing data** and confirm it. It stays on until you leave the page. The console then takes any statement and says how many rows it changed.

In PostgreSQL you are now the superuser of that database's server. In MySQL you are the user the apps sign in as, who has rights on the database Havn made and not on the server.

You can send several statements at once, with a semicolon between them. They run in order, and the console shows the answer of the last one only. If one of them fails, you see its error, and those after it do not run. PostgreSQL then undoes them all, and MySQL keeps what those before it did.

Run what takes longer than a minute, such as building an index on a large table, as a [one-off command](jobs.md#run-a-command-once) of a linked app instead.

## When there is no console

- **Redis** has none, because it does not speak SQL. Run `redis-cli` as a [one-off command](jobs.md#run-a-command-once) of a linked app, if the app's image has it.
- While a database is created, restored, upgraded or restarted with new memory, it cannot be asked. The console says which of these it is.
- If the database's server does not answer, neither does the console.
