# Command line reference

Every command and option of the havn program, with an example of each. With it you run apps, databases and servers from a terminal or a CI job instead of the browser.

The program that runs Havn is also its command line: one file called `havn`, or `havn.exe` on Windows. On a server set up by [the installer](install.md) it is there already, as `/usr/local/bin/havn`. Copy that file to use it on another Linux computer with the same kind of processor and a system that is not older than the one it was built on. For any other, such as Windows or a Mac, [build the program from its source](try-havn.md#get-the-program). Nobody has tried it on a Mac.

| About | Commands |
|---|---|
| [Apps](#apps) | [`apps:list`](#havn-apps-list), [`apps:create`](#havn-apps-create), [`apps:destroy`](#havn-apps-destroy), [`logs`](#havn-logs), [`fleet`](#havn-fleet) |
| [Deploys](#deploys) | [`deploy`](#havn-deploy), [`rollback`](#havn-rollback), [`release:command`](#havn-release-command), [`release:stop-first`](#havn-release-stop-first), [`release:scan`](#havn-release-scan) |
| [Processes](#processes) | [`ps:list`](#havn-ps-list), [`ps:scale`](#havn-ps-scale), [`ps:restart`](#havn-ps-restart), [`ps:stop`](#havn-ps-stop), [`ps:start`](#havn-ps-start), [`ps:add`](#havn-ps-add), [`ps:command`](#havn-ps-command), [`ps:remove`](#havn-ps-remove), [`jobs:run`](#havn-jobs-run) |
| [Variables](#variables) | [`variables:list`](#havn-variables-list), [`variables:set`](#havn-variables-set), [`variables:remove`](#havn-variables-remove), [`variables:release`](#havn-variables-release) |
| [Volumes](#volumes) | [`volumes:list`](#havn-volumes-list), [`volumes:add`](#havn-volumes-add), [`volumes:remove`](#havn-volumes-remove), [`volumes:backups`](#havn-volumes-backups), [`volumes:backup`](#havn-volumes-backup), [`volumes:download`](#havn-volumes-download), [`volumes:restore`](#havn-volumes-restore), [`volumes:nightly-on`](#havn-volumes-nightly-on), [`volumes:nightly-off`](#havn-volumes-nightly-off), [`volumes:pause-on`](#havn-volumes-pause-on), [`volumes:pause-off`](#havn-volumes-pause-off) |
| [Marketplace](#marketplace) | [`market:list`](#havn-market-list), [`market:install`](#havn-market-install) |
| [Databases](#databases) | [`db:list`](#havn-db-list), [`db:backups`](#havn-db-backups), [`db:backup`](#havn-db-backup), [`db:download`](#havn-db-download), [`db:restore`](#havn-db-restore), [`db:restore-test`](#havn-db-restore-test), [`db:upgrade-check`](#havn-db-upgrade-check), [`db:upgrade`](#havn-db-upgrade), [`db:copy-to`](#havn-db-copy-to), [`db:copy-stop`](#havn-db-copy-stop) |
| [Object storage](#object-storage) | [`storage:list`](#havn-storage-list), [`storage:create`](#havn-storage-create), [`storage:key`](#havn-storage-key), [`storage:expire`](#havn-storage-expire), [`storage:copy`](#havn-storage-copy), [`storage:copy-start`](#havn-storage-copy-start), [`storage:copy-stop`](#havn-storage-copy-stop), [`storage:copies`](#havn-storage-copies), [`storage:put-back`](#havn-storage-put-back) |
| [Servers](#servers) | [`servers:list`](#havn-servers-list), [`servers:history`](#havn-servers-history), [`servers:token`](#havn-servers-token), [`servers:close`](#havn-servers-close), [`servers:open`](#havn-servers-open), [`servers:empty`](#havn-servers-empty), [`servers:remove`](#havn-servers-remove), [`servers:give-up`](#havn-servers-give-up), [`servers:clean-up`](#havn-servers-clean-up), [`servers:auto-clean`](#havn-servers-auto-clean) |
| [People](#people) | [`people:list`](#havn-people-list), [`people:invite`](#havn-people-invite), [`people:link`](#havn-people-link) |
| [Alerts](#alerts) | [`alerts:channels`](#havn-alerts-channels), [`alerts:email`](#havn-alerts-email), [`alerts:address`](#havn-alerts-address), [`alerts:on`](#havn-alerts-on), [`alerts:off`](#havn-alerts-off), [`alerts:test`](#havn-alerts-test), [`alerts:remove`](#havn-alerts-remove) |
| [Certificates](#certificates) | [`dns:set`](#havn-dns-set), [`dns:remove`](#havn-dns-remove) |
| [Havn itself](#havn-itself) | [`update`](#havn-update), [`backup:target`](#havn-backup-target), [`backup:now`](#havn-backup-now), [`backup:take-over`](#havn-backup-take-over) |
| [On the server](#on-the-server) | [`server`](#havn-server), [`join`](#havn-join), [`agent`](#havn-agent), [`restore`](#havn-restore), [`key:export`](#havn-key-export) |

Not everything has a command. Domains, limits, health checks, rules and tokens are set in the web UI or through the [HTTP API](http-api.md). That is also where you make and change jobs, run a one-off command and create a database.

`havn --help` lists the commands, `havn deploy --help` explains one, and `havn --version` prints the version.

## Connect

Tell the program where Havn is and who asks. Create a token under **Admin > Tokens** ([in the demo](demo:/admin/tokens)); what each kind of token may do is on [Tokens and approvals](tokens.md).

```sh
export HAVN_URL=https://havn.example.com
export HAVN_TOKEN=havn_...          # the token you were shown
havn apps:list
```

In PowerShell that is `$env:HAVN_URL = "https://havn.example.com"`, and the same for the token.

| Option | Variable | What it is |
|---|---|---|
| `--url` | `HAVN_URL` | Where Havn answers, with `http://` or `https://`. `http://127.0.0.1:7080` when not given, which is Havn on the same computer. |
| `--token` | `HAVN_TOKEN` | The token to sign in with. Better given as the variable: others on the same computer can read an option in the list of running programs. |
| `--reason` | `HAVN_REASON` | Why you ask, up to 500 characters. Whoever [decides on the command](#when-a-command-waits-for-a-person) reads it. |

An option wins over its variable. `--url` and `--token` go before the command; behind it they are refused:

```sh
havn --url https://havn.example.com apps:list
```

On the server itself you can use the operator's token, which the installer put into a file that only root can read:

```sh
sudo -i
. /etc/havn/havn.env
export HAVN_TOKEN=$HAVN_BOOTSTRAP_TOKEN
havn apps:list
```

Commands are refused for the same reasons as in the web UI, in the same words, and are written to [the audit log](audit-log.md) under the token's name.

## Confirm with --yes

The program never asks a question back, so it can run where nobody types. A command that deletes or overwrites something wants `--yes` instead. Without it nothing is changed: it says what would happen, and ends with an error.

```sh
havn apps:destroy shop          # says what would be deleted
havn apps:destroy shop --yes    # deletes it
```

## When a command waits for a person

When a [token](tokens.md#decide-on-a-request) asks for something that destroys, it is not done at once. The command prints `Waiting for a person to approve it, as request 4. Nothing was done yet.` and ends with exit code 1. An admin decides under **Admin > People**, and Havn then does it without the command being run again. Running it again meanwhile makes no second request.

This goes for `rollback`, `variables:release`, `update`, `db:upgrade`, `servers:empty`, `servers:give-up`, `servers:clean-up`, `servers:auto-clean`, `volumes:nightly-off`, `storage:put-back`, every command that ends in `destroy`, `remove` or `stop` except `variables:remove`, and for `volumes:restore --over`, `db:restore --over-live` and `storage:expire --days`. With the token of an AI agent, `ps:add`, `ps:command`, `release:command` and every `volumes:restore` wait too.

The operator's token is the exception: what it asks for is done at once.

Say why you ask, and the person who decides does not have to guess:

```sh
havn --reason "the shop has moved to another server" apps:destroy shop --yes
```

## Use it in a script

| Exit code | Meaning |
|---|---|
| 0 | It was done, or it was begun and goes on in Havn. |
| 1 | It failed, was refused, waits for a person, wants `--yes`, or Havn could not be reached. The reason is printed after `error:`. |
| 2 | The command was written wrongly, such as with an unknown option. Nothing was sent. |

What a script may want to read goes to standard output: lists as tables with a heading, times in UTC such as `2026-12-19T03:10:00Z` (only `logs` differs). Errors and remarks go to standard error. There is no JSON output; use the [HTTP API](http-api.md) for that.

Most commands return as soon as Havn has taken them. These wait for the end and fail if it did not go well: `deploy --wait`, `variables:release --wait`, `db:upgrade-check`, `db:upgrade`, `dns:set`, `alerts:test`, `backup:now` and `update`. When Havn does not answer they keep asking for two minutes, so a `deploy --wait` goes on through a restart of Havn. Ctrl+C ends the waiting and not the work.

## Options for another server's login

`backup:target`, `db:copy-to` and `restore` all go to a place outside Havn. What the addresses look like and which rights the login needs is on [Keep backups on another server](backup-targets.md).

| Option | Variable | What it is |
|---|---|---|
| `--user` | `HAVN_TARGET_USER` | The access key of S3 storage, or the user on an SFTP server. |
| `--secret` | `HAVN_TARGET_SECRET` | The secret of the access key, or the password. Better given as the variable or in a file. |
| `--secret-file` | | A file with the secret, the password or a private key without a passphrase in it. It wins over `--secret`. |
| `--endpoint` | `HAVN_TARGET_ENDPOINT` | Where the S3 storage answers, such as `https://s3.example.com`. Leave it out for Amazon S3. |
| `--region` | `HAVN_TARGET_REGION` | The region of the S3 storage, such as `eu-north-1`. `us-east-1` when not given. |

## Options for the files on the server

`server`, `restore` and `key:export` work on Havn's own files and need no token. They have to find those files:

| Option | Variable | What it is |
|---|---|---|
| `--config` | `HAVN_CONFIG` | [The settings file](settings.md). `./havn.toml` when not given, if there is one. |
| `--data-dir` | `HAVN_DATA_DIR` | [The folder Havn keeps its data in](data-directory.md). It wins over `data_dir` in the settings. |

An installed server has them in `/etc/havn/havn.toml` and `/var/lib/havn`.

## Apps

More about them on [Create, stop and delete apps](apps.md).

### havn apps:list

```sh
havn apps:list
```

Lists the apps with their state, how many replicas each process has, and the release that is live. A token for deploys sees only its own apps.

### havn apps:create

```sh
havn apps:create shop
```

Creates an app. It has one process, `web`, with one replica, and runs once something is [deployed](#havn-deploy) to it. A name has at most 30 lower-case letters, digits and hyphens, and begins with a letter.

### havn apps:destroy

```sh
havn apps:destroy shop --yes
```

Stops the app's containers and deletes it, with its releases, variables, domains, jobs, logs, volumes and the code that was pushed to it. This cannot be undone. The backups of its volumes are kept for 30 days. Refused while a deploy of the app runs or waits.

- `--yes`: do it. Without this the command lists what would go.

### havn logs

```sh
havn logs shop
```

Prints the newest lines the app's containers wrote, at most 120, and ends. Each begins with the time of day, in [Havn's time zone](settings.md#time-zone), and the container. To follow the log or to search further back, open the app's **Logs** page. See [Logs](logs.md).

### havn fleet

```sh
havn fleet
```

Prints every server and every container with its state, how much CPU and memory it uses, and how often it was restarted. The same is on [the page Fleet](demo:/).

## Deploys

What happens during one is on [How a deploy works](deploys.md).

### havn deploy

```sh
havn deploy shop --image ghcr.io/acme/shop:1.4.2 --wait
havn deploy shop --git https://github.com/acme/shop --branch main
havn deploy shop --push --branch main
```

Deploys a new release of an app. Say where it comes from with one of these:

- `--image`: an image that exists already. See [images](images.md).
- `--git`: the https address of a Git repository with a Dockerfile, which the server [builds](builds.md). The token for a private one is given in the web UI, on the app's **Deploy** page.
- `--push`: code that is [pushed to Havn](git-push.md). Prints the commands for pushing it, and deploys what was pushed last. From then on every push of the branch is deployed.

And if you need them:

- `--branch`: the branch to build, or with `--git` also a tag.
- `--dockerfile`: where the Dockerfile is, seen from the build folder.
- `--context`: the build folder, inside the repository.
- `--wait`: print the deploy's log until it ends, and fail unless it succeeded. Use it [in CI](ci.md).

`--branch`, `--dockerfile` and `--context` go with `--git` and `--push`, and stay as the app has them when left out. What you give becomes the app's setup, which is then on [its Deploy page](demo:/apps/shop/deploy).

Without `--wait` the command returns when the deploy has begun. If [a rule](rules.md) wants a second admin to approve it, `--wait` waits for that too. A deploy that a freeze window refuses, or that the scan of its image stops, can only be let through by a person in the web UI.

### havn rollback

```sh
havn rollback shop v3
```

Goes back to an earlier release, as a new deploy. Only a release that was live before can be taken. The image and the variables are the old ones; processes, limits and volumes stay as they are now, and the release command does not run. Changes to a database are not taken back. An app that is stopped has to be [started](#havn-ps-start) first. While a deploy of the app runs, the rollback waits until that one has ended.

The release is `v3` or `3`. The app's **Overview** lists them under **Releases**. The command does not wait for the end.

### havn release:command

```sh
havn release:command shop                      # print it
havn release:command shop "bin/migrate"        # set it
havn release:command shop ""                   # take it away
```

Prints or sets what runs once in every new release before it goes live. It holds from the next deploy on. See [Run a command before each release](release-command.md).

### havn release:stop-first

```sh
havn release:stop-first shop          # print whether it is on
havn release:stop-first shop on
havn release:stop-first shop off
```

Prints or sets whether each deploy stops the old containers before it starts the new ones, for a program that cannot run twice at the same time. Visitors get an error meanwhile. It holds from the next deploy on. See [Stop the old containers first](deploys.md#stop-the-old-containers-first).

### havn release:scan

```sh
havn release:scan shop
havn release:scan shop v3
```

Prints what the scan of a release's image found: secrets, and known holes in its packages. Without a release it is about the newest one. An image is only scanned while [a rule asks for that](image-scanning.md).

## Processes

An app is made of processes, such as `web` and a worker, and each runs in one or more containers, its replicas. See [Processes, replicas and limits](processes.md).

### havn ps:list

```sh
havn ps:list shop
```

Lists the app's processes: what each runs, its replicas with the bounds they stay in, and the CPU and memory each replica may use.

### havn ps:scale

```sh
havn ps:scale shop web=3
```

Sets how many replicas one process has. The number has to be within the bounds of the process, which are 1 to 6 until you change them on the app's **Scaling and health** page. Refused while a deploy of the app runs, while the app is stopped, and when no server has room for even one more.

### havn ps:restart

```sh
havn ps:restart shop web
```

Restarts the containers of a process, one replica at a time.

### havn ps:stop

```sh
havn ps:stop shop
```

Stops all containers of an app. Nobody can reach it until you start it again. Its releases, settings and volumes are kept. It asks for no `--yes`.

### havn ps:start

```sh
havn ps:start shop
```

Starts an app that was stopped, with the release it had.

### havn ps:add

```sh
havn ps:add shop worker "bin/worker"
```

Gives an app a process that works in the background. Put the command in quotes. It starts with a deploy of the live release, which begins at once; if that fails, the process is taken away again. An app that does not run gets it when it next starts.

### havn ps:command

```sh
havn ps:command shop worker "bin/worker --queue mail"
havn ps:command shop web ""                     # what the image itself starts
```

Changes what a process runs, also as a deploy. An empty command means the one that is in the image.

### havn ps:remove

```sh
havn ps:remove shop worker --yes
```

Takes a background process away, as a deploy. Refused for the process that serves the web, and for one that has a volume.

- `--yes`: do it.

### havn jobs:run

```sh
havn jobs:run shop nightly-export
```

Starts a [job](jobs.md) of the app now, beside its schedule, and does not wait for its end. If a run of it is still going, the job's own setting decides: this one is skipped, waits, or runs beside it. Refused while the app is stopped. Jobs are made on the app's page **Jobs**, which also shows how each run went.

## Variables

What an app gets as environment variables. A change is saved first, and nothing that runs has it until it is released. See [Variables and secrets](variables.md).

### havn variables:list

```sh
havn variables:list shop
```

Lists the variables with who set them last, and beside each the change that waits for a release. Of a secret it shows only that there is one. A value is cut after 80 characters.

### havn variables:set

```sh
havn variables:set shop GREETING="Hello from Havn" LOG_LEVEL=debug
havn variables:set shop STRIPE_SECRET_KEY --file stripe-key.txt
```

Saves new values, for the app to use once they are [released](#havn-variables-release). Give each as `NAME=value`, or one name alone: then its value is read from a file or the standard input, without the line end at its end. That is the way for a value of several lines, and the only one for a secret, because other users of a computer can read what is typed into a command.

- `--file`: a file with the value of the one name in it.
- `--secret`: keep the value secret. A secret stays one without this. A new variable becomes one if its name [looks like a secret](variables.md#bring-over-a-env-file).

### havn variables:remove

```sh
havn variables:remove shop LOG_LEVEL
```

Saves that variables are to go. They do when that is released, so it asks for no `--yes`. A new variable that was never released is forgotten at once.

### havn variables:release

```sh
havn variables:release shop --wait
```

Makes every change that waits live, also those that other people saved, after listing them. An app that runs gets a new release of the image it has, with [a deploy](deploys.md). One that is stopped or was never deployed uses the values when it next starts. Refused while a deploy of the app runs and during a [freeze window](rules.md#stop-deploys-for-a-while).

- `--wait`: print the deploy's log until it ends, and fail unless it succeeded.

## Volumes

A volume is disk that outlives a container. See [Volumes](volumes.md), and [Back up and restore volumes](volume-backups.md).

### havn volumes:list

```sh
havn volumes:list shop
```

Lists the app's volumes: the process each belongs to, the path it appears at, how full it is, its server, and its newest backup. The names in the first column are what the other commands want.

### havn volumes:add

```sh
havn volumes:add shop web /data --size 10
havn ps:restart shop web
```

Gives a process a volume at a full path in its containers. The process sees it from its next restart, and from then on runs only on the server the volume is on.

- `--size`: how much it is meant to hold, in GiB, from 1 to 1,000. This is not a limit: nothing stops the volume from growing past it, and no alert is sent.

The app has to be running, no deploy of it may be under way, and the server needs that much free disk.

### havn volumes:remove

```sh
havn volumes:remove shop shop-data-1a2b3c4d --yes
```

Deletes a volume with everything on it. The files go once no container has them open, so restart the process afterwards. Its backups are kept for 30 days.

- `--yes`: do it.

### havn volumes:backups

```sh
havn volumes:backups                      # every volume with its newest backup
havn volumes:backups shop-data-1a2b3c4d   # the backups of one
```

Lists backups, with the number that the commands below ask for. Without a volume it also shows deleted volumes whose backups are still kept. With one it says too whether a backup or a restore is running, and how the last one ended.

### havn volumes:backup

```sh
havn volumes:backup shop-data-1a2b3c4d
```

Backs up a volume now. It returns at once; `volumes:backups` shows how it ends.

### havn volumes:download

```sh
havn volumes:download shop-data-1a2b3c4d --backup 12 --to shop-data.tar.gz
```

Writes a backup to a file on your computer, a gzipped tar. If only the [backup target](backup-targets.md) still has it, Havn fetches it from there first and the command waits.

- `--backup`: the number of the backup.
- `--to`: the file to write. Left out, it is the volume's name with the number, in this folder. A file that exists is not overwritten.

### havn volumes:restore

```sh
havn volumes:restore shop-data-1a2b3c4d --backup 12 --mount /old-data
havn volumes:restore shop-data-1a2b3c4d --backup 12 --over shop-data-1a2b3c4d --yes
```

Restores a backup, into a new volume or over an existing one. It returns at once and says where to look for the end.

- `--backup`: the number of the backup.
- `--mount`: make a new volume of it, at this path, from the next restart.
- `--app` and `--process`: with `--mount`, who gets the new volume. Left out, those the backup is of.
- `--over`: the volume that is to hold what is in the backup, and nothing else. The app is stopped meanwhile, and what is on the volume is backed up first.
- `--yes`: do it, with `--over`.

### havn volumes:nightly-on

```sh
havn volumes:nightly-on shop-data-1a2b3c4d
```

Backs up a volume every night. New volumes are backed up already.

### havn volumes:nightly-off

```sh
havn volumes:nightly-off shop-data-1a2b3c4d --yes
```

Stops the nightly backups of a volume.

- `--yes`: do it.

### havn volumes:pause-on

```sh
havn volumes:pause-on shop-data-1a2b3c4d
```

Stops the app while its volume is copied, every night too. Use it for files that must all be from one moment, such as an SQLite database.

### havn volumes:pause-off

```sh
havn volumes:pause-off shop-data-1a2b3c4d
```

Lets the app go on while its volume is copied.

## Marketplace

[Programs that many people run](marketplace.md), ready to install.

### havn market:list

```sh
havn market:list
havn market:list blog
```

Lists what the marketplace has, or only what has to do with the words after it.

### havn market:install

```sh
havn market:install wordpress blog --wait
```

Installs a program as a new app, with its database, its volumes and its passwords. The second word is the name of the app; without it, the app is called what the program is. PostgreSQL, MySQL, Redis and buckets are refused, since they are no apps.

- `--node`: the server to put it on. Without it, Havn takes the first with room.
- `--wait`: wait until it runs and print the deploy's log. The command fails if the deploy does.

## Databases

A database is created, linked to an app and deleted on the page **Databases**, not here. See [Databases](databases.md).

### havn db:list

```sh
havn db:list
```

Lists the databases with their kind, their newest backup, how the last [restore test](database-backups.md#check-that-backups-work) ended, and where the newest backup was copied to.

### havn db:backups

```sh
havn db:backups shop-db
```

Lists the backups of a database, newest first: the number, when and why it was made, the version it was taken on, its size, whether it passed a restore test, and where it was copied to. One that failed shows the reason instead of a size. Below the list it says what Havn is doing with the database now, how the last such work ended, and what the last restore test found.

### havn db:backup

```sh
havn db:backup shop-db
```

Backs up a database now. It does not wait; `db:backups` shows how it ends.

### havn db:download

```sh
havn db:download shop-db --backup 12 --to shop.dump
```

Writes a backup to a file on your computer. If only the [backup target](backup-targets.md) still has it, Havn fetches it from there first and the command waits.

- `--backup`: the number of the backup.
- `--to`: the file to write. Left out, it is `shop-db-12.dump` in this folder. A file that exists is not overwritten.

### havn db:restore

```sh
havn db:restore shop-db --backup 12
```

Restores a backup into a new database beside this one, called `shop-db-restored`. Look at it, and link the app to it if it is what you want. The command does not wait. It prints the name of the new database, and `db:backups` with that name shows how it ends. If that breaks off, the new database is removed, and `db:backups shop-db` says why. See [Back up and restore databases](database-backups.md).

- `--backup`: the number of the backup.
- `--over-live`: put it in place of what this database holds now. That is backed up first, and the apps that use it are stopped meanwhile.
- `--yes`: do it, with `--over-live`.

### havn db:restore-test

```sh
havn db:restore-test shop-db
```

Restores the newest backup into a copy that is thrown away again, to prove that it can be done. The command does not wait; `db:backups` shows how it ends.

### havn db:upgrade-check

```sh
havn db:upgrade-check shop-db --to 18.7
```

Says what stands in the way of an upgrade and guesses how long apps would be without the database. Changes nothing. Fails if there is a problem.

- `--to`: the version, as the database's page offers it.

### havn db:upgrade

```sh
havn db:upgrade shop-db --to 18.7 --yes
```

Upgrades a database and waits for the end. You cannot go back to the old version afterwards. If the upgrade fails, the old version runs again and the command fails. See [Upgrade a database](database-upgrades.md).

- `--to`: the version to upgrade to.
- `--yes`: do it.

### havn db:copy-to

```sh
export HAVN_TARGET_SECRET=...
havn db:copy-to s3://acme-backups/databases --user AKIAEXAMPLE --endpoint https://s3.example.com
```

Copies every backup of databases and volumes to another server, those made already first, and every bucket each night. The address begins with `s3://` or `sftp://`; a folder is refused. The login is given with [these options](#options-for-another-servers-login).

This is not where Havn's own data goes: that is [`backup:target`](#havn-backup-target).

### havn db:copy-stop

```sh
havn db:copy-stop --yes
```

Copies nothing there any more. What is there stays, but backups that are only there can no longer be restored from Havn.

- `--yes`: do it.

## Object storage

Buckets for files, used with the S3 protocol. These commands are refused until [object storage is turned on](object-storage.md).

### havn storage:list

```sh
havn storage:list
```

Lists the buckets: how many objects each holds, their size, when objects are deleted by age, and the newest copy.

### havn storage:create

```sh
havn storage:create invoice-pdfs
```

Creates a bucket. A name has 3 to 63 lower-case letters, digits and hyphens. Nobody can read it without a key.

### havn storage:key

```sh
havn storage:key invoice-pdfs --label "billing uploads"
```

Creates an access key for one bucket and prints it with its secret and the endpoint. The secret is not shown again.

- `--label`: what the key is for, at most 40 characters.
- `--read-only`: the key may read and list, and nothing more.

### havn storage:expire

```sh
havn storage:expire invoice-pdfs --days 365 --yes
havn storage:expire invoice-pdfs --never
```

Deletes objects by age, every night at 03:10.

- `--days`: delete what was last written more than this many days ago, from 1 to 3,650.
- `--never`: delete nothing by age.
- `--yes`: do it, with `--days`.

### havn storage:copy

```sh
havn storage:copy invoice-pdfs
```

Copies a bucket to the backup target now. The target is the one set with [`db:copy-to`](#havn-db-copy-to). See [Copies of buckets](bucket-copies.md).

### havn storage:copy-start

```sh
havn storage:copy-start invoice-pdfs
```

Copies a bucket every night, and once now. New buckets are copied already.

### havn storage:copy-stop

```sh
havn storage:copy-stop invoice-pdfs --yes
```

Copies a bucket no more. The copies there are deleted 14 days after the last one was made.

- `--yes`: do it.

### havn storage:copies

```sh
havn storage:copies invoice-pdfs
```

Lists the copies of a bucket by their time, newest first.

### havn storage:put-back

```sh
havn storage:put-back invoice-pdfs --copy 2026-12-19T03:10:00Z --yes
```

Puts back what was deleted or changed in a bucket since a copy was made. What was added since stays. It does not wait: **Manage** beside the bucket, on the page **Object storage**, shows how it ended.

- `--copy`: the copy, written as `storage:copies` lists it.
- `--yes`: do it.

## Servers

Havn can run containers on more servers than its own. See [Add and remove servers](servers.md).

### havn servers:list

```sh
havn servers:list
```

Lists the servers: whether each reports, what it runs, how many containers, its free memory, and the version of its agent.

### havn servers:history

```sh
havn servers:history tor-2
```

Prints what happened to a server, newest first, also which containers could not be moved off it and why.

### havn servers:token

```sh
havn servers:token
```

Makes a join token and prints the command to run on the new server, for Linux and for Windows. The token lets one server join, within a day. One you made earlier and did not use stops working. Only the operator's token may do this. Without it, make the token in the web UI, under **Admin > Servers**.

### havn servers:close

```sh
havn servers:close tor-2
```

Places no new containers on a server. What runs there keeps running.

### havn servers:open

```sh
havn servers:open tor-2
```

Places containers on a server again. Also calls off emptying it.

### havn servers:empty

```sh
havn servers:empty tor-2          # says what would go where
havn servers:empty tor-2 --yes
```

Moves the containers of a server to the others, two at a time, for example before you restart it. What has a volume or is a database stays where it is.

- `--yes`: do it. Without this the command says for each container where it would go, or why nowhere.

### havn servers:remove

```sh
havn servers:remove tor-2 --yes
```

Takes a server out of Havn, after moving its containers to the others. What has nowhere to go stops. Databases and volumes are not moved: they stay on the server's disks, where Havn cannot reach them any more. The server Havn itself runs on cannot be removed.

A server that no longer reports is removed at once. Havn cannot tell it to stop then, so shut it down yourself, or its containers run twice.

- `--yes`: do it. Without this the command says what would go where.

### havn servers:give-up

```sh
havn servers:give-up tor-2 --yes
```

Starts on the other servers what a server ran that no longer reports. Refused while it does report. If it is alive after all, its containers run twice until it reports again.

- `--yes`: do it. Without this the command says what would go where.

### havn servers:clean-up

```sh
havn servers:clean-up tor-1          # says what would go
havn servers:clean-up tor-1 --yes
```

[Removes what nothing uses](fleet.md#free-disk-space) from a server's disk: old images, stopped containers and the build cache. Volumes stay. A release whose image Havn built cannot be rolled back to once that image is gone.

- `--yes`: do it. Without this the command lists what would go, with sizes.

### havn servers:auto-clean

```sh
havn servers:auto-clean                      # print what is set
havn servers:auto-clean on
havn servers:auto-clean --from 80 --keep 10
```

Prints or sets when Havn [cleans up servers by itself](fleet.md#let-havn-do-it). It holds for all servers.

- `on` or `off`: whether it does. Left out, that stays as it is.
- `--from <percent>`: how full a disk is when Havn starts, from 50 to 95. In a new installation 85.
- `--keep <builds>`: how many of the newest images that Havn built are kept for each app, from 1 to 50. In a new installation 5. This holds for `servers:clean-up` too.

## People

Who can sign in. These are for whoever runs the server: they work while nobody can sign in, and only the [operator's token](tokens.md#use-the-operators-token) may invite and link. See [People and signing in](people.md).

### havn people:list

```sh
havn people:list
```

Lists the people with their email address and when they were last active, and the links that were made and not used yet.

### havn people:invite

```sh
havn people:invite marin@example.com
```

Invites somebody new, and prints the link that lets them in. It works once, for 7 days. If an email server is set up, Havn sends it to them too.

### havn people:link

```sh
havn people:link tora@example.com
```

Prints a new link for somebody, by the email address they have in Havn. Whoever is in Havn already makes [another passkey](people.md#get-back-in-without-a-passkey) with it, and keeps the ones they have. For somebody who was only invited it is a new invitation. An earlier link of theirs stops working.

## Alerts

Where alerts are sent. A channel is `email`, `slack`, `mattermost`, `teams` or `webhook`. See [Get alerts by email and chat](alert-channels.md).

### havn alerts:channels

```sh
havn alerts:channels
```

Lists the channels: where each sends to, whether it is on, and whether the last message arrived.

### havn alerts:email

```sh
export HAVN_SMTP_PASSWORD=...
havn alerts:email --host smtp.example.com --user havn@example.com --from havn@example.com
```

Sets up the email server that alerts and invitations go out through. Only the operator's token may do this, or a person in the web UI.

- `--host`: the name of the email server.
- `--from`: the address Havn's email comes from.
- `--port`: left out, 587, 465 or 25, by the encryption.
- `--security`: `starttls`, `tls` (encrypted from the start), or `none`, for a server that asks for no login. `starttls` when not given.
- `--user`: left out when the server asks for no login.
- `--password`, better given as `HAVN_SMTP_PASSWORD`: left out, the one Havn has stays, if server and user stay the same too.

### havn alerts:address

```sh
havn alerts:address https://hooks.example.com/havn --channel webhook
```

Posts alerts to a chat or a program, at the address of its incoming webhook. Whoever has the address can post there, so it is better to put it into `HAVN_ALERT_ADDRESS` and to leave it out of the command. Only the operator's token may do this, or a person in the web UI.

- `--channel`: `slack`, `mattermost`, `teams`, or `webhook` for a program that reads JSON. It can be left out when the address shows which it is.

### havn alerts:on

```sh
havn alerts:on slack
```

Sends alerts through a channel that was switched off.

### havn alerts:off

```sh
havn alerts:off slack
```

Sends no alerts through a channel. It stays set up.

### havn alerts:test

```sh
havn alerts:test slack
```

Sends a test message and waits. Prints `It arrived.`, or fails with the reason.

### havn alerts:remove

```sh
havn alerts:remove slack --yes
```

Forgets where a channel goes, with its address or password.

- `--yes`: do it.

## Certificates

A certificate for a wildcard such as `*.example.com` is proven with a record that Havn puts at your DNS provider. That needs a credential. See [Certificates](https.md).

### havn dns:set

```sh
havn dns:set shop --provider cloudflare --credential "$CLOUDFLARE_TOKEN"
havn dns:set --default-addresses --provider cloudflare --credential "$CLOUDFLARE_TOKEN"
```

Gives Havn a credential for a DNS provider and waits until the provider has said whether it is good. One that was accepted before stays in use until then. Name an app, whose wildcard domains it proves, or `--default-addresses`.

- `--default-addresses`: it proves one certificate for the default addresses of all apps.
- `--provider`: `cloudflare`, `route53`, `desec` or `gandi`.
- `--credential`: the provider's API token. For Route 53, the access key and its secret with a colon between them. You can put it into `HAVN_DNS_CREDENTIAL` and leave the option out, so that it does not show in the list of running programs.

### havn dns:remove

```sh
havn dns:remove shop --yes
```

Forgets a credential. Wildcard certificates are not renewed without one.

- `--default-addresses`: the one for the default addresses, instead of an app's.
- `--yes`: do it.

## Havn itself

### havn update

```sh
havn update --check
havn update
```

Updates Havn to its newest version and waits until that runs. Containers keep running. If the new version does not start, the old one is put back and the command fails. A Havn that you built without a release key cannot do this. See [Update Havn](updates.md).

- `--check`: only say whether there is a newer version.

It asks for no `--yes`, and is refused while a deploy or a backup of Havn runs.

### havn backup:target

```sh
havn backup:target /mnt/backups/havn
havn backup:target sftp://nas.example.com/backups/havn --user havn --secret-file ./backup-key
```

Sets where [Havn's own data](backup-havn.md) is backed up to, every hour, and makes the first backup now. The place is a folder on Havn's server, best a network share or another disk, or an address that begins with `s3://` or `sftp://`. The login is given with [these options](#options-for-another-servers-login).

### havn backup:now

```sh
havn backup:now
```

Backs up Havn's own data now and waits for the end.

### havn backup:take-over

```sh
havn backup:take-over --yes
```

Has a Havn that was made with [`havn restore`](#havn-restore) take over from the old one: it backs up every night and every hour again, and writes to the backup targets. The old Havn [has to be off for good](restore-havn.md#have-it-take-over). `--yes` says that it is; without it nothing is done. The token of a program is refused: use [the operator's](tokens.md#use-the-operators-token).

## On the server

These run on the server itself and use its files, not a token. The installer takes care of the first three, so you rarely type them.

### havn server

```sh
havn server --config /etc/havn/havn.toml --proxy
```

Runs Havn: the web UI, the API, and the containers of this server. Its options are on [Settings reference](settings.md#options-of-havn-server):

- Where it is reached: `--listen`, `--public-url`.
- Apps and their certificates: `--proxy`, `--proxy-http`, `--proxy-https`, `--acme-directory`.
- Object storage: `--storage`, `--storage-listen`, `--storage-url`.
- Containers: `--runtime`, `--engine`, `--node-name`.
- Access and alerts: `--bootstrap-token`, `--alert-webhook`.
- For working on Havn: `--dev`, `--no-passkey`, `--dev-upstream`.

### havn join

```sh
sudo havn join https://havn.example.com --data-dir /var/lib/havn-agent
```

Adds this server to a Havn that runs on another one, with the token that `servers:token` makes. The command from **Admin > Servers** runs it for you. Afterwards [`havn agent`](#havn-agent) has to run here.

The address has to begin with `https://`. The token can follow it, but every user of the server could read it there: leave it out and type it in, or set `HAVN_JOIN_TOKEN`.

- `--name`: what Havn calls this server. Its host name when not given.
- `--data-dir`, or `HAVN_DATA_DIR`: the agent's folder, `havn-agent` when not given. `havn agent` needs the same one.

### havn agent

```sh
havn agent --data-dir /var/lib/havn-agent
```

Runs the agent of a server that joined. It connects to Havn, which starts and stops the containers here over that connection. The containers keep running when the agent stops.

- `--data-dir`, or `HAVN_DATA_DIR`: the folder `havn join` used.
- `--runtime`, or `HAVN_RUNTIME`, and `--engine`, or `HAVN_ENGINE`: as for [`havn server`](settings.md#options-of-havn-server). The runtime is the one Havn itself was started with.

### havn restore

```sh
havn restore --from /mnt/backups/havn --key havn-recovery-key.txt --config /etc/havn/havn.toml
```

Brings Havn back from a backup of its own data, into a data folder that is empty. Run it before you install Havn on the new server, because the installer starts Havn. The restored one makes no backups by itself and writes to no backup target until [`backup:take-over`](#havn-backup-take-over). All the steps are on [Restore Havn on a new server](restore-havn.md).

- `--from`: the folder or address Havn backed up to. The newest backup is used. For another, add its name (`havn-backup-….havnbak`) after a slash.
- `--key`: the copy of the encryption key you kept with `key:export`.
- The login of an `s3://` or `sftp://` address, with [these options](#options-for-another-servers-login).
- `--host-key`: the fingerprint of the SFTP server's key, as **Admin > Havn itself** showed it. Havn then signs in only if the server shows that key. Without it, the key is trusted and printed.

### havn key:export

```sh
sudo havn key:export --config /etc/havn/havn.toml > havn-recovery-key.txt
```

Prints the key that locks every secret Havn stores. Keep the file away from this server: without it neither Havn's data nor a backup of it can be opened, and whoever has both can read every secret.
