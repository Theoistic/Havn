# Advice on scaling

Havn watches how much CPU and memory your containers use, and suggests how many replicas and what limits they need. Nothing changes until you say so.

## Find the advice

Open **Attention**. Advice is on the tab **Now**, below the [alerts](alerts.md). [The demo has several](demo:/attention) to try.

Each piece says what to change, why, with the figures behind it, and what applying it does. The advice is about the [processes](processes.md) of your apps, never about databases or servers.

An app needs 15 minutes of figures without a gap before there is advice about its load. Until then it is in the card **Still watching**, with the reason. When a server is silent or Havn itself does not run, there is a gap, and the 15 minutes start again.

## What Havn suggests

The limit is the most that one replica may use. "p95" is the value that was exceeded only 5% of the time.

| Suggestion | When |
|---|---|
| Run one more replica | Over 15 minutes, the CPU (p95) of more than half of the replicas is above 75% of the limit |
| Run one replica fewer | Over 6 hours, the CPU (p95) of the busiest replica is below 25% of the limit |
| Give it more memory | It was killed for reaching its memory limit. The new limit is at least 25% higher |
| Lower the memory limit | Over 30 days, it never used more than 40% of it. The new limit leaves 25% above what it used 99% of the time |
| Lower the CPU limit | Over 6 hours, the CPU (p95) of the busiest replica is below 30% of a limit of at least 0.5 cores. The new limit is about twice what that replica used, and at most half the old one |
| It keeps restarting | One container restarted 3 times within 10 minutes, and not for memory |

The number of replicas stays between the fewest and the most that [the process may have](processes.md#set-the-bounds-and-limits). There is never advice to lower CPU and change the replicas at the same time.

For an app that keeps restarting there is nothing to apply. **Open its logs** takes you to where the reason is.

Advice about load appears once its reason has held for 10 minutes, and goes away once the reason has been gone for 30 minutes. If a process is killed for memory or keeps restarting, the advice comes at once.

## Decide

- **Apply** makes the change. Another number of replicas takes effect at once, and nothing restarts. A new limit goes live as [a deploy](deploys.md): new replicas start beside the old ones, unless the app [stops the old containers first](deploys.md#stop-the-old-containers-first).
- **Snooze for a day** puts it away for 24 hours.
- **Dismiss** says no. The same advice does not come back for a day, unless things have become clearly worse.

**Apply** is refused while the app is stopped or being deployed, when no server has room, and when the change would leave the process's bounds. If somebody changed the same thing meanwhile, the advice is withdrawn instead.

There is no command for advice. An [AI agent](ai-agents.md) can read it, and then scale the app with a tool of its own.

## See whether it helped

Havn looks at the figures again 15 minutes after you applied the advice, or an hour after for memory. Until then **Attention > Past advice** says **Measuring**, and after that one of these:

- **Helped** or **No change**.
- **Made it worse, undone**: Havn put it back by itself, and the [audit log](audit-log.md) says so. That is the only change the advisor makes without asking.
- **Came true**: you dismissed it, and what it warned of happened.
- **Not measured**: it was not applied, somebody changed the same thing meanwhile, or there were not enough figures.

With **Undo** you take back a change you applied, as long as nobody has changed the same thing since. **Reopen** brings back what you snoozed or dismissed. The page keeps the newest 200 pieces of advice, and [the demo shows a few weeks of them](demo:/attention/advice).

> [!NOTE]
> The demo also suggests scaling by the clock and moving replicas to another server, and applies some advice by itself. A server does none of that.
