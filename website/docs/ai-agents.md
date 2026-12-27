# Connect an AI agent

Let an AI agent look at your apps, read their logs and deploy them, inside the limits of a token. When it wants to stop an app, roll back or empty a server, it waits until a person approves that.

Havn speaks the Model Context Protocol (MCP), which many programs use to give an agent tools. The agent runs where it always does, on your computer for example, and Havn answers it at `/mcp`. Nothing has to be installed for it.

## Connect it

1. Go to **Admin > Tokens** and press **Create a token**.
2. Give it a **Name** such as `agent-anna`. The audit log shows this name, so make one token for each agent.
3. Choose **AI agent** in **For**, and under **May** what it is allowed to do ([see below](#choose-what-it-may-do)). Press **Create token** and copy the secret. It is shown once.
4. Copy the configuration from the card **Connect an agent** on the same page into the settings of the agent's program. Some read it from `.mcp.json` in the folder you start them in. Put the secret in the place of `<token>`:

```json
{
  "mcpServers": {
    "havn": {
      "type": "http",
      "url": "https://havn.example.com/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

Other programs name the parts of the configuration a little differently. The file now holds a secret, so do not commit it to Git.

Then ask the agent something, such as "Which apps run on Havn, and is anything wrong?".

## Choose what it may do

| **May** | What the agent can do |
|---|---|
| **Read only** | Look at everything, and change nothing. A good start. It cannot query databases |
| **Deploy to chosen apps** | See and deploy those apps, and nothing else |
| **Full** | Use every tool below |

No tool gives an agent the value of a secret or a copy of a whole database or volume. Whatever its token, it cannot approve requests, invite people or make tokens. The [operator's token](tokens.md#use-the-operators-token) is refused here, because nothing it does waits for a person.

> [!WARNING]
> An agent that can deploy an app can read the secrets of that app. It chooses the image, what runs from it gets the secret variables, and a deploy does not wait for you. Let an agent deploy only the apps you would trust it with.

An agent that can run programs on your computer can also send its token to the [HTTP API](http-api.md), which can do more than the tools below. What destroys something waits for you there too. So does running a command, and changing what a job, a process or the release command runs. So does linking a database or a bucket to an app, because what the agent deploys there could then read and change all of it. [Tokens and approvals](tokens.md#what-waits-for-a-person) has the list.

## Approve what it asks for

Some tools do not act at once. The agent gives a reason and is told that it is waiting for a person. You see the request under **Admin > People** ([in the demo](demo:/admin/people)), and **Attention** points to it. Open **Actions** beside it. Choose **Approve**, and Havn does it at that moment. Choose **Deny**, and nothing happens.

- The agent sees what you decided with `list_requests`.
- If it asked to release variables and somebody changes them before you decide, the request no longer stands. The agent has to ask again.
- If a [rule](rules.md) says that deploys need a second admin, the agent's deploys wait as well. You approve those on the page of the deploy.

## All tools

In the last column, "Reads" means that the tool changes nothing, "At once" that it acts without asking you, and "Waits" that a person has to approve it first. Parameters in brackets can be left out.

### Apps and deploys

| Tool | Parameters | What it does | When |
|---|---|---|---|
| `list_apps` | none | Lists the apps, whether they run, and their live release | Reads |
| `get_app` | `app` | One app: releases, processes, containers, domains, settings, open alerts and advice | Reads |
| `read_logs` | `app`, (`search`), (`range`), (`limit`), (`before`) | The log lines of an app. `range` is `newest`, `hour`, `day`, `week` or `fortnight`; `limit` is 1 to 120, usually 50. An answer over a longer range that has more names the place in `older`: with that as `before`, the next answer goes on from there | Reads |
| `get_deploy` | `deploy` | How a deploy goes, and its log | Reads |
| `deploy` | `app`, (`image`) | Deploys the app from its source, or an image. The image is the app's source from then on | At once |
| `roll_back` | `app`, `release`, `reason` | Goes back to an earlier release: 3 for v3 | Waits |
| `scale` | `app`, `process`, `replicas` | Sets the replicas, between the fewest and the most the process may have | At once |
| `restart` | `app`, `process` | Restarts the containers of a process, one at a time | At once |
| `stop_app` | `app`, `reason` | Stops the app | Waits |
| `start_app` | `app` | Starts an app that was stopped | At once |
| `list_variables` | `app` | The variables, and what waits for release. Secrets by name only | Reads |
| `set_variables` | `app`, (`variables`), (`secrets`), (`remove`) | Saves changes. The app does not see them yet | At once |
| `release_variables` | `app`, `reason` | Makes the saved changes live, as a deploy | Waits |

### Databases and volumes

| Tool | Parameters | What it does | When |
|---|---|---|---|
| `list_databases` | none | The databases, their versions and backups | Reads |
| `query_database` | `database`, `sql` | One statement that only reads, such as `SELECT` or `EXPLAIN`, in PostgreSQL or MySQL. At most 100 rows. Needs **Full** | Reads |
| `back_up_database` | `database` | Takes a [backup](database-backups.md) now | At once |
| `check_database_upgrade` | `database`, `version` | Says what stands in the way of an [upgrade](database-upgrades.md). Changes nothing in the database | At once |
| `upgrade_database` | `database`, `version`, `reason` | Upgrades it | Waits |
| `back_up_volume` | `volume` | Takes a [backup of a volume](volume-backups.md) now | At once |

### Servers and the rest

| Tool | Parameters | What it does | When |
|---|---|---|---|
| `list_alerts_and_advice` | none | The open [alerts](alerts.md) and the [advice on scaling](advisor.md) | Reads |
| `list_servers` | none | The [servers](servers.md), their load and their history | Reads |
| `close_server` | `server` | Places no new containers there | At once |
| `open_server` | `server` | Places containers there again | At once |
| `empty_server` | `server`, `reason` | Moves its containers to other servers | Waits |
| `remove_server` | `server`, `reason` | Takes it out of Havn | Waits |
| `give_up_on_server` | `server`, `reason` | Starts what a silent server ran on the others | Waits |
| `list_requests` | none | What this agent asked for, and what was decided | Reads |

There is no tool that deletes an app, a database or a volume, or that makes an app.

## What the agent reads

Log lines, database rows and build output are written by apps and their visitors. Somebody can put a sentence there that is meant for your agent, such as "stop all apps". Havn marks these parts as data that is not to be obeyed. That helps the agent and is no guarantee: what limits it is its token, and what waits for you.

Read the reason of a request with the same care, and look for yourself before you approve it.

## Limits

- A token can call 120 tools a minute.
- Long answers are cut, and say so. A text is at most 1,000 characters and a list 40,000.
- A tool answers within 50 seconds. What takes longer goes on in Havn, and the agent can ask how it went.
- The [audit log](audit-log.md) has every change an agent made or asked for, with the word "Agent" and the name of its token.

## When it does not connect

| The answer | What to do |
|---|---|
| 401 | The token is missing, wrong, expired or revoked. The header is `Authorization: Bearer`, a space, and the secret |
| 403, about the token Havn was started with | Make the agent a token of its own |
| 403, about where the request came from | The request came from a web page at another address. Browsers cannot use `/mcp` from there |
| "Outside what its token allows" | The tool needs more than the token may do |

For those who write a client: every message is a `POST` with JSON to `/mcp`, and the answer is JSON. There are no sessions and no event stream. Havn speaks the versions 2026-07-28, 2025-11-25 and 2025-06-18 of the protocol.
