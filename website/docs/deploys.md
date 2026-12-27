# How a deploy works

What happens between starting a deploy and the old release stopping, and how to watch, cancel, approve and undo it.

A deploy takes an image or your code and makes a new **release** of an app from it: `v1`, `v2` and so on. The new release starts beside the one that is live. Visitors are moved to it only when it is healthy, and then the old one stops.

## Start a deploy

1. Open the app and go to the tab **Deploy** ([in the demo](demo:/apps/shop/deploy)).
2. Under **Where the code comes from**, press **Change** and choose the **Source**: **Push to Havn**, **Git repository** or **Image**. Press **Save**. Saving deploys nothing.
3. Press **Deploy now**.

From the command line, one of these:

```sh
havn deploy shop --image ghcr.io/acme/shop:1.4.2 --wait
havn deploy shop --git https://github.com/acme/shop --branch main --wait
havn deploy shop --push --wait    # what was last pushed to Havn
```

With `--wait` the command shows the log and ends with an error if the deploy does not succeed. Without it, the command ends as soon as the deploy has started.

Each source has its own page: [an image](images.md), [code you push](git-push.md) and [a Git repository elsewhere](git-repositories.md).

## Watch it

**Deploy now** opens the page of the deploy ([in the demo](demo:/apps/shop/deploys/38)), with its steps and its log. The deploy runs on the server, so you can close the page or stop the command. If Havn itself restarts meanwhile, it carries on with the deploy afterwards.

![A deploy under way: its seven steps, the log, and how many requests go to the new release.](../pictures/deploy.png)

Deploys are numbered for the whole installation, not for each app. All are kept as long as the app; its **Deploy** tab lists the newest 10. Logs are kept for each app's newest 20 deploys. Of a very long log, Havn keeps the first 300 lines and the newest, up to 2,000 lines or 256 KiB.

## The steps

| Step | What happens | Longest |
|---|---|---|
| **Build the image** | Havn fetches your code and [builds it](builds.md). Skipped for an image. | 30 minutes |
| **Scan the image** | Only if a rule asks for [image scanning](image-scanning.md). | 30 minutes |
| **Run the release command** | Runs your [release command](release-command.md), such as a database migration, once. Skipped if there is none. | 30 minutes |
| **Start the new containers** | Pulls the image and starts the new containers beside the old ones. | 10 minutes |
| **Wait for them to be healthy** | Every container has to stay up for 5 seconds, and those of `web` have to pass the [health check](health-checks.md). | 2 minutes |
| **Move traffic over** | Requests go to the new release a fifth at a time, one step each second. | |
| **Stop the old containers** | They get time to finish their requests. | |

The first deploy of an app has no old release, so it skips the last two steps and is live as soon as it is healthy.

An app can also be set to stop the old containers before the new ones start: see [Stop the old containers first](#stop-the-old-containers-first).

Old and new containers run side by side for a while, so the servers need room for both. If there is none, the deploy fails and says what each server lacks. [Where the containers run](apps.md#where-the-containers-run) explains how Havn chooses a server.

## Stop the old containers first

Some programs lock their files, so a second copy does not start while the first one has the [volume](volumes.md) open. Side by side, every deploy of such a program would fail. Have Havn stop the old containers before it starts the new ones: open the app, tab **Deploy**, and under **The old release** turn on **Stop the old containers first**. Or:

```sh
havn release:stop-first shop on
havn release:stop-first shop        # prints whether it is on
```

It holds from the next deploy on, and also for deploys that only bring changed variables, limits or the new password of a database. Programs from the [marketplace](marketplace.md) that need it have it on already.

> [!WARNING]
> Nothing of the app runs from when the old containers stop until the new ones are healthy. Visitors get an error meanwhile. Turn on the [maintenance page](domains.md#show-a-maintenance-page) before the deploy if you want them to see that instead.

- **The order.** The image is built and scanned and the release command runs while the old release still serves. Then the old containers stop, the new ones start, and the release is live as soon as they are healthy. No traffic is moved over.
- **Room.** The servers need room for one release only. Havn checks that before it stops anything.
- **If it does not go through.** When the new release fails or you cancel the deploy, the new containers are stopped and the old release starts again. If Havn itself restarts meanwhile, it carries on where it was.
- **If an old container does not stop** within about 5 minutes, the deploy fails and nothing new is started.

Leave it off for programs that can run twice: they stay reachable during a deploy. The replicas of one release run side by side in any case, so a program that locks its files needs one replica.

## When a deploy fails

The new containers are stopped, and the release that was live goes on serving, or starts again if it was [stopped first](#stop-the-old-containers-first). Only what the release command changed in the database stays changed: Havn cannot undo it.

The page of the deploy says in which step it failed and why. The alert **Deploy failed** goes to the person who started the deploy, or to every admin if a token, a deploy hook or Havn itself started it.

Repair the cause and press **Run again**, which deploys the same source anew.

A deploy that only changed settings cannot be run again. Changed variables wait under **Variables**, where you can release them again. Limits and processes you change once more under **Scaling and health**.

## When a deploy waits

An app has one deploy at a time. One that you start meanwhile is **Waiting its turn** and starts by itself. If a third is started, it takes the place of the waiting one, which ends as **Replaced** and never runs.

A deploy also waits while the app has to stand still, such as when its database is being restored or upgraded. Its page says for what.

## Cancel a deploy

Press **Cancel the deploy** on its page, and again in the question that follows. The new containers are stopped, and the old release stays, or starts again if the deploy had [stopped it first](#stop-the-old-containers-first). The command line cannot cancel a deploy, and stopping `havn deploy --wait` with Ctrl+C does not either.

Once all visitors have been moved to the new release, it is too late to cancel. Roll back instead.

## Roll back

On the app's tab **Overview** ([in the demo](demo:/apps/shop)), find the release under **Releases** and press **Roll back**, and again in the question that follows. Or:

```sh
havn rollback shop v3
```

You can go back to any release that was live before, as long as there is an image of it. Of those that Havn built it [keeps the newest 5](fleet.md#how-many-builds-are-kept) when a disk is cleaned up. A rollback is a deploy too, and makes a release with a new number.

- **Comes back:** the image and the variables of that release.
- **Stays as it is now:** the number of replicas, processes, commands, limits, volumes, and the addresses and passwords of linked databases.
- **Is not touched:** the data. A migration is not undone, and the release command does not run. Check that the old code can work with the database as it is now.

Freeze windows, scans and the second admin do not hold a rollback up. The rule that [allows only certain registries](images.md#allow-only-certain-registries) does apply. If you use a [token](tokens.md) with full access, a person has to approve the rollback first. A token that may only deploy cannot roll back at all.

While a deploy of the app runs, the rollback waits until that one has ended. To go back at once, cancel the deploy first.

A stopped app cannot be rolled back. [Start it](apps.md#stop-and-start-an-app) first.

## Approve a deploy

With the [rule](rules.md#have-a-second-admin-approve-each-deploy) **Production deploys need a second admin**, a deploy stops after the build and the scan, before anything changes. Another admin opens its page and presses **Approve** or **Deny**. Whoever started the deploy cannot approve it, and neither can a token, except the [operator's](tokens.md#use-the-operators-token). After a denial, **Ask again** starts the same deploy anew.

## Deploy during a freeze

In a [freeze window](rules.md#stop-deploys-for-a-while), a time that an admin set aside, new deploys are refused. In the web UI you can still press **Deploy anyway**; the audit log then records it with your name. Tokens and the deploy hook cannot. For changed variables, limits or processes there is no such button. Rolling back, scaling and restarting work as always.

## Deploy a stopped app

Deploying a stopped app starts it with the new release. If the deploy fails, the app stays stopped.
