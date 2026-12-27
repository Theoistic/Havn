# Create, stop and delete apps

Create an app, see how it is doing, restart it, stop it, start it again and delete it.

An app is one container image that Havn runs for you, with its [processes](processes.md), its releases, its [variables](variables.md), [domains](domains.md), [volumes](volumes.md) and [scheduled jobs](jobs.md). [The words Havn uses](what-is-havn.md#the-words-havn-uses) explains each.

## Create an app

In the web UI, open **Apps**, press **New app**, type a **Name** and press **Create app**. Or:

```sh
havn apps:create shop
```

The new app is empty: nothing runs until you deploy something to it. It starts out with one process, `web`, that has one replica with at most 0.5 cores and 512 MiB of memory.

The name has 1 to 30 lower-case letters, digits and hyphens. It starts with a letter and does not end with a hyphen. It becomes part of the app's address, such as `shop.apps.example.com`, and cannot be changed later.

Is it a program that many people run, such as WordPress? Then [install it from the marketplace](marketplace.md), with all that belongs to it.

Otherwise, [deploy an image](images.md) or [push your code](git-push.md). If the app answers `/` with an error, as many APIs do, [set another path to check](health-checks.md) before the first deploy, or that deploy fails.

## See how an app is doing

**Apps** lists all apps with their state, live release, replicas and last deploy. In the terminal:

```sh
havn apps:list
havn ps:list shop    # the processes of one app
```

| State | What it means |
|---|---|
| Never deployed | No deploy has succeeded yet, so there is nothing to run. |
| Running | Every replica runs. |
| Deploying | A deploy is under way. |
| Waiting for approval | A deploy waits for [a second admin](rules.md#have-a-second-admin-approve-each-deploy). |
| Deploy failed | The last deploy failed. The release before it still serves. |
| Degraded | Fewer replicas answer than you asked for. |
| Unknown | The replicas are on a server that does not report. They may well be running. |
| Maintenance | Visitors get the [maintenance page](domains.md#show-a-maintenance-page). |
| Stopped | Somebody stopped the app. |

Open an app to see its tab **Overview** ([in the demo](demo:/apps/shop)): the processes, each container with its server and what it uses, and the releases. A container is named after its app, process, release and number: `shop-web-r14-0` is the first `web` container of v14. Press one to [look inside](fleet.md).

## Restart a process

On **Overview**, press **Restart** beside the process. Or:

```sh
havn ps:restart shop web
```

The replicas restart one at a time, so the others keep answering. A process with one replica does not answer for some seconds. During a deploy only the replicas of the release that is live restart.

A restarted container runs the same release with the same variables. To use changed variables, [release them](variables.md#add-or-change-a-variable) instead.

You do not have to restart what crashed. Havn starts a container that ended again after 5 seconds, every time, and counts it under **Restarts**. Too many in a short time raise an [alert](alerts.md).

## Stop and start an app

On **Overview**, under **Running**, press **Stop the app**, and later **Start the app**. Or:

```sh
havn ps:stop shop
havn ps:start shop
```

Stopping removes every container of the app. Its releases, variables, domains, certificates and data stay. Visitors get an error page, and its scheduled jobs do not run. To show visitors a friendlier page while the containers keep running, use the [maintenance page](domains.md#show-a-maintenance-page) instead.

Starting runs the live release again. [Deploying a stopped app](deploys.md#deploy-a-stopped-app) starts it too, with the new release.

- With a [token](tokens.md) that you made in the web UI, `ps:stop` waits until a person approves it.
- You cannot stop an app while a deploy of it runs or waits. Cancel the deploy first.
- You cannot start an app while a database or a volume it uses is being restored. Wait for that to end.

## Delete an app

On the app's tab **Scaling and health**, under **Delete this app**, press **Delete shop**. Type the name and press **Delete shop for good**. Or:

```sh
havn apps:destroy shop          # says what would be deleted, and deletes nothing
havn apps:destroy shop --yes
```

> [!WARNING]
> There is no way back. The containers, releases, variables, certificates, jobs, log lines and the code pushed to Havn go at once, and so do the app's volumes with all files in them.

What stays:

- [Databases](databases.md) the app was linked to, with their backups, and [buckets](object-storage.md) with their files. Delete those on their own.
- [Backups of its volumes](volume-backups.md), for 30 days.

The app's domains are free for other apps from then on. If a volume is on a server that was removed from Havn, only Havn's record of it goes: the files stay on that server's disk.

With a [token](tokens.md) that you made in the web UI, nothing is deleted until a person approves it. While a deploy of the app runs or waits, it is not deleted: cancel the deploy first.

## Where the containers run

With more than one [server](servers.md), Havn picks one for each new container. It has to be a server that reports, that is not closed to new containers, and that has enough memory left. Among those, Havn takes the one with the fewest replicas of the same process, and if that is a tie, the one with the most free memory. What runs already is not moved.

Memory counts as taken when it is promised, not when it is used. Every container and every database counts with its whole limit, and what the server uses for itself comes on top.

Some things bind an app to a server:

- A process with a volume runs only on the server where the volume is.
- An app that uses a database runs only on the server of that database.
- An app runs only on servers with the operating system of Havn's own server.

If no server has room for a replica, what runs is left alone and the app's page says what is missing. Lower the replicas or their memory, or add a server.
