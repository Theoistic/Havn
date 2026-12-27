# Alerts

Havn raises an alert when a server, an app, a job or a backup needs a person. This page says what to do with one, what raises one, and how to change that.

Alerts are raised from the first minute, but nobody gets a message until you say where to send it. That takes a few minutes: [Get alerts by email and chat](alert-channels.md).

## See what is wrong

Open **Attention**. The tab **Now** lists the open alerts, critical ones first, with [advice on scaling](advisor.md) below them. The number beside **Attention** in the menu counts everything there that waits for you, and is red while an alert is open. [The demo has some](demo:/attention) to look at.

![Open alerts, each with what happened, who was told, and buttons to acknowledge or mute it.](../pictures/attention.png)

Each alert says what is wrong and since when, and who was told and how. Most have a button that leads to what the alert is about.

The same page also shows deploys that wait for [a second admin](rules.md#have-a-second-admin-approve-each-deploy), and requests of [tokens](tokens.md#decide-on-a-request) that wait for a decision.

## Decide what to do with an alert

You do not close an alert. It closes by itself once its cause is gone, and **Earlier alerts** keeps it. Until then you can say that you know about it:

- **Acknowledge**: you are on it. The alert moves to **Earlier alerts**, and nobody is told of it again until it is over.
- **Mute for a day**: the same for 24 hours. If the cause is still there after that, the alert opens again and everybody is told again.
- **Reopen**, on **Earlier alerts**: takes either of them back.

## What raises an alert

There are nine rules, and all are on in a new installation. The numbers here are those Havn starts with.

| Rule | Level | Raised when | What you can change |
|---|---|---|---|
| **Server not reporting** | Critical | Havn has not reached a server, or Docker on it, for 60 s. This holds for its own server too | The seconds, 10 to 3600 |
| **App down** | Critical | No container of the app runs for 60 s | The seconds, 10 to 3600 |
| **Restart loop** | Critical | One container restarts 3 times within 10 minutes | The restarts, 2 to 50 |
| **Deploy failed** | Warning | The newest deploy of an app failed: its build, its [release command](release-command.md) or a [health check](health-checks.md) | On or off |
| **Disk filling** | Warning | At its current rate, a server's disk is full within 30 days | The days, 1 to 365 |
| **Agent behind** | Warning | A server that joined runs an older version than Havn itself. The page lists this rule once a second server has joined | On or off |
| **Job failed** | Warning | A [scheduled job](jobs.md) that asks for an alert failed with its tries used up, or could not start | On or off |
| **Backups failing** | Critical | A backup of a volume or a [database](database-backups.md#check-that-backups-work) was not taken, a restore test of a database failed, a copy does not reach the [backup target](backup-targets.md), Havn's own backup fails or cannot be read back, or a [restored Havn](restore-havn.md#have-it-take-over) has not taken over for 2 days | On or off |
| **Certificate ending** | Warning | The certificate of a domain ends within 14 days | The days, 1 to 29 |

Every admin is told, with one exception: a failed deploy is only for the person who started it. If a token, a hook or Havn itself started it, every admin is told.

### What the rules leave out

- **App down** is not raised for an app that you stopped, that shows its maintenance page, that has never been deployed, or that is being deployed.
- When a server stops reporting, you get one alert about the server and none about its apps, because Havn does not know: they may still be running.
- **Restart loop** does not count restarts that a deploy or a person asked for. Its text gives the exit code. 137 means that the container was killed for using more memory than its [limit](processes.md).
- **Disk filling** needs figures of at least a day before it can say anything.
- Havn renews its certificates 30 days before they end. **Certificate ending** thus means that renewing [has failed for a while](https.md#when-there-is-no-certificate), or that you [uploaded the certificate](https.md#use-a-certificate-of-your-own) and have to upload the next one.
- **Deploy failed** stays until a later deploy of the app goes through, and **Job failed** until a later run succeeds.

## Change a rule

Go to **Attention > Alert settings**, to the card **What raises an alert**. Beside a rule with a number, both buttons are under **Actions**.

- **Change** sets the number of a rule that has one. Type it and press **Save**.
- **Switch off** stops a rule. Its open alerts close, and it raises nothing until you press **Switch on**.

The rules hold for the whole installation: one app cannot have a number of its own. There is no command for them.

## Know how often you are told

- Ten failing containers of one process are one alert.
- An alert that stays open is repeated once a day, unless somebody acknowledges it.
- Whoever was told is also told when it is over, ten minutes after the cause went away. If the cause comes back before that, it is still the same alert and nobody is told again.

## What Havn does not tell you

> [!WARNING]
> If Havn itself is down, or its server is, nothing can raise an alert. Have a monitoring service somewhere else ask for `/api/health` at Havn's address, and for a page of an app that matters to you.

There is no rule for these:

- a database that stopped
- slow answers and failed requests, which [Analytics](analytics.md) shows

Havn makes no phone calls and has no on-call plan. A critical alert is sent like any other. The demo shows phone calls, an on-call plan and planned maintenance: a real Havn has none of the three.
