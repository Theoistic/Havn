# Scheduled jobs and one-off commands

Run a command of your app by the clock, such as a nightly export, or once, such as a repair of some data. Each run gets a container of its own, beside the ones that serve visitors.

Both are on the app's page **Jobs** ([in the demo](demo:/apps/shop/jobs)). The command line can only [start a job that is there](cli.md#havn-jobs-run). A program can use the [HTTP API](http-api.md).

A run has the image, the variables and the linked databases of the app, but not its volumes. [What a run gets](#what-a-run-gets) has the details.

## Schedule a job

1. On **Jobs**, press **New job**.
2. Give it a **Name** and the **Command**, such as `bin/export --yesterday`.
3. Type the **Schedule**. The form says it back in words, with the next three times.
4. Press **Create job**.

![The form for a new job: name, command, schedule, time zone, and what happens when a run fails.](../pictures/jobs.png)

An app has at most 20 jobs.

### Write a schedule

A schedule has the five parts that cron uses: minute, hour, day of the month, month, day of the week.

| Schedule | When it runs |
|---|---|
| `0 3 * * *` | every night at 03:00 |
| `*/15 * * * *` | every 15 minutes |
| `30 8 * * mon-fri` | at 08:30 from Monday to Friday |
| `0 6 1 * *` | at 06:00 on the first of each month |
| `0 4 * * 0` | at 04:00 on Sundays |
| `@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly` | at the start of each |

- If you give both a day of the month and a day of the week, the job runs when either fits.
- Sunday is `0` or `7`, and a range may end with it, such as `fri-sun`. Any other range that would start over has to be written in two, such as `22-23,0-5` for the hours of a night.
- There are no seconds, and no `@reboot`.

The times are read in the **Time zone** of the job: that of the installation, or UTC. On the night the clocks go forward, a job set inside the missing hour does not run. On the night they go back, one set inside the double hour runs twice. In UTC neither happens.

### Choose what happens when something goes wrong

| Setting | What it does | At first |
|---|---|---|
| **If the last run is still going** | **Skip this run**, **Wait, then run**, or **Run both at once**. Only one run waits. | Skip this run |
| **Stop a run after (minutes)** | Ends a run that hangs. It counts as failed. From 1 to 1440. | 30 |
| **Try again after a failure (times)** | Runs it again straight away, up to 5 times. | 0 |
| **Alert when a run fails for good** | Raises an [alert](alerts.md) when no try is left, and when a run was missed and is not made up for. | on |
| **Make up for a missed run** | Runs it once, late, if no server had room or Havn was not running at the time. | off |

## Follow, pause and change a job

**Scheduled jobs** lists each job with its next time and how the last run went. Press **Actions** beside a job for:

- **Run now** starts a run at once, beside the schedule. So does `havn jobs:run shop nightly-export`. If a run is still going, it does what you chose for that case.
- **Pause** stops the schedule until you press **Resume**. What was due meanwhile is not made up.
- **Change** edits it. A run that is going finishes as it started.
- **Delete** removes the job. The record of its runs stays, and a run that is going is not stopped.

**Runs** says how each run went: succeeded, failed with its exit code, timed out, stopped, skipped, missed or unknown. A command that ends with any exit code other than 0 has failed. **Stop** ends a run that is going. It is not tried again.

What a job prints is in the app's [logs](logs.md). Search there for the name of the job.

### Why a run did not happen

- **Skipped:** the last run was still going, the app was stopped, or nothing was deployed yet. Skipped runs raise no alert and are not made up.
- **Missed:** no server had room, Havn was not running when the run was due, or the container could not start. **Make up for a missed run** helps in the first two cases, **Try again after a failure** in the last.
- **Unknown:** the server went away during the run, so nobody can say how it ended. It raises an alert and is not tried again.

A run may stop half way, and it may come twice: after a failure, or in the double hour. Write jobs so that running them again does no harm.

## Run a command once

On **Jobs**, under **Run a command once**, type the **Command** and press **Run**. You see what it prints as it runs. You can close the page: the command goes on, and **Show output** brings it back later.

- You cannot type anything into it. A command that asks a question gets no answer.
- Up to 3 commands of an app run at once, and each is stopped after an hour.
- Havn keeps the end of the output, up to 2,000 lines or 256 KiB. It is on this page only, not in the logs. The page lists the newest 8 commands of the app. Havn keeps the newest 60 of all apps together, and forgets older ones with what they printed.
- Every admin can read the output, and so can some [tokens](tokens.md#choose-what-it-may-do). Havn hides the values of [secrets](variables.md#secrets) in it, but it cannot recognise them in every form. So do not have a command print one.
- It also runs while the app is stopped, as long as a release is live.

**Stop** ends the command. What it had changed stays changed.

> [!WARNING]
> The text of a one-off command is written to the [audit log](audit-log.md). Do not type a password into it. Put it in a [secret](variables.md) and use the variable.

To run something in a container that is running already, such as looking at a file there, open [the container's page](fleet.md#run-a-command-in-a-container) instead. To change a database with each deploy, use the [release command](release-command.md).

## What a run gets

A scheduled run and a one-off command each start a fresh container from the release that is [live](deploys.md), with the app's [variables](variables.md) and its linked databases.

- It has no [volumes](volumes.md). To work on files in a volume, use a [background process](processes.md).
- It may use 0.25 cores, and as much memory as the app's first process (usually `web`), up to 512 MiB.
- The command runs in the shell of the image, [not through its entrypoint](processes.md#what-a-command-runs-in), and has at most 500 characters.
- When it is stopped, it gets the signal to stop and then the app's [time to stop](health-checks.md#time-to-stop), before it is killed.
- When it ends, its container is removed. What it wrote to its own disk is gone.
