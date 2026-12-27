# Run a command before each release

Run a database migration, or anything else that has to happen once, before new code goes live. If the command fails, the new code stays out and the release that runs now carries on.

## Set the command

1. Open the app and go to the tab **Deploy** ([in the demo](demo:/apps/shop/deploy)).
2. On the card **Release command**, press **Change the release command**.
3. Type the command, such as `bin/migrate`, and press **Save**.

With the command line:

```sh
havn release:command shop "bin/migrate"
havn release:command shop       # prints the one that is set
havn release:command shop ""    # takes it away
```

Saving runs nothing. The command runs with every deploy of new code that begins from now on.

An app has one release command, of at most 500 characters. For anything longer, put a script in the image and run that.

## Know what the command can use

Havn starts one container for the command, from the new image, however many replicas the app has. The command gets:

- the app's [variables](variables.md), also those of the databases and buckets linked to it
- the same CPU and memory limits as a replica of `web`, the [process](processes.md) that answers web requests

It does not get the app's [volumes](volumes.md), so it cannot change files there.

It runs in the shell of the image, [without the image's entrypoint](processes.md#what-a-command-runs-in). If it needs what the entrypoint does, let it call that: `/entrypoint.sh bin/migrate`. An image without a shell cannot run a release command.

The text of the command is shown on the app's page, by the command line and in the deploy's log, so keep passwords out of it. Save them as [secret variables](variables.md#secrets), and the command finds them in its environment.

## See what it printed

On the app's tab **Deploy**, open the deploy from the list **Deploys so far**. What the command prints is in the deploy's log, in the lines marked `release`. `havn deploy --wait` prints the same log in your terminal. Havn hides the values of [secrets](variables.md#secrets) there, but it cannot recognise them in every form. So do not have the command print one.

## When the command fails

A command fails when it ends with an exit code other than 0, or takes longer than 30 minutes, fetching the image included. The deploy then fails, nothing of the new code starts, and the live release goes on.

> [!WARNING]
> Havn cannot undo what the command changed. The old release runs during the command, and goes on after it if the command or a later step, such as the [health check](health-checks.md), fails. So make each migration one that the release before it can live with. For example, add a column in one release, and remove the old column in a later one.

To try again, press **Run again** on the page of the failed deploy, or deploy anew. Both run the command from the beginning, so it must do no harm when it runs a second time. Many migration tools keep a list of what they have done, and skip it.

If the command was stopped because it used too much memory, the deploy says so. Raise the memory limit of `web` under **Scaling and health** and deploy again.

If somebody [cancels the deploy](deploys.md#cancel-a-deploy), the command is stopped where it is.

## Know when it runs

The command runs after the image is built, [scanned](image-scanning.md) and [approved](rules.md#have-a-second-admin-approve-each-deploy), as far as you asked for those, and before the first container of the new release starts. [How a deploy works](deploys.md) shows all the steps.

Before it runs, Havn checks that the servers have room for the whole new release beside the one that runs. If they do not, the deploy fails first, and your database is not touched.

It does not run for:

- a restart
- a rollback: the old code comes back, and what the command changed in the database stays
- a deploy that only changes settings, such as variables or limits

The page of such a rollback or deploy says "Not needed for this deploy" at that step.

## When Havn does not know how it ended

Havn never runs the command twice for the same deploy. If the server it runs on is lost, or Havn itself is cut off at the wrong moment, it may not know whether the command finished. The deploy then fails and says that. Look at the database before you deploy again.

A new deploy waits while the command of an earlier one is still being stopped, and says so in its log. If the server it runs on no longer reports, the new deploy goes on, with a warning in the log.
