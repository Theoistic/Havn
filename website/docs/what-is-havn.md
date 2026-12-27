# What Havn is

Havn runs your web apps on a Linux server of your own. This page says what it can do, what its words mean, what runs where, and what it needs.

You give Havn code with a Dockerfile, or a container image that is already built. It starts the containers, sends visitors to them over https, and keeps databases, files, logs and backups beside them.

Havn is one program, `havn`. It serves a web UI, and the same program is the command line you use from a terminal. Scripts can use its [HTTP API](http-api.md), and [AI agents](ai-agents.md) can work with it too.

You can look around before you install anything: the [demo](demo:/) is the real web UI on a made-up cluster in your browser.

## What you can do with it

- **Deploy.** Run [an image](images.md), [push code with Git](git-push.md), or let Havn follow [a Git repository elsewhere](git-repositories.md). A new version starts beside the old one and takes over only when it works. You can [go back](deploys.md#roll-back) to an earlier one.
- **Install.** Take a ready program, such as WordPress or Nextcloud, from [the marketplace](marketplace.md).
- **Serve.** Every app has an address of its own from the start. Add [your own domains](domains.md); Havn gets their [certificates](https.md).
- **Keep data.** Run [PostgreSQL, MySQL and Redis](databases.md) with backups, give apps [disk that stays](volumes.md), and store files in [object storage](object-storage.md).
- **Work in the background.** Run [workers](processes.md) beside the web process, and [commands on a schedule](jobs.md).
- **Watch.** See what every container uses, read [logs](logs.md), get [alerts](alerts.md), and take [advice](advisor.md) on how much CPU and memory an app needs.
- **Grow.** Add [more servers](servers.md) and spread apps over them.

![The page of an app: its processes with their replicas, its containers with their CPU and memory, and its releases, each with a button to roll back.](../pictures/app.png)

## The words Havn uses

| Word | What it means |
|---|---|
| App | One program of yours, with a name such as `shop`. |
| Process | A command that an app runs. Every app has the process `web`, which answers visitors. Others work in the background. |
| Replica | One container of a process. A process with three replicas runs three times. |
| Release | One version of an app: an image together with its variables. An app's releases are called v1, v2 and so on. |
| Deploy | The work of bringing a release live. Deploys are numbered for the whole installation, so the first deploy of an app can be deploy 42. |
| Variable | An environment variable of an app. A secret is a variable that is stored encrypted and hidden. |
| Default address | The address an app has from the start, such as `shop.apps.example.com`. |
| Domain | An address of your own that leads to an app. |
| Volume | Disk that belongs to a process and outlives its containers. |
| Bucket | A place for files in Havn's object storage, which programs use with the S3 protocol. |
| Server | A machine that runs containers for Havn. |
| Passkey | What a person signs in with, in place of a password. A browser, a phone or a security key keeps it. |
| Token | What a program signs in with. |
| Admin | A person who can sign in. Havn has no other roles: everybody you invite can do everything. |

## What runs where

Havn runs as a service on one Linux server, beside Docker. Docker runs the containers of your apps and databases. Havn tells it what to start and stop, and keeps what it knows in [one folder](data-directory.md).

Visitors reach your apps through Havn's own reverse proxy. That is the part of Havn that listens on ports 80 and 443 and passes each request to a container of the right app.

Other servers can join. Each runs Docker and a small agent, which is the same `havn` program in another role. The agent connects to Havn by itself, so those servers need no open port. Visitors still come in through the first server.

When Havn stops, for example during an [update](updates.md), the containers go on running. But until it is back, visitors reach no app, object storage does not answer, and an app's container that crashes is not started again.

## What it needs

- A Linux server with systemd and Docker, on which you can be root. A new Ubuntu server [sets itself up](install.md#set-up-a-new-server).
- Two DNS records that point at it: a name for Havn, and a wildcard for the apps.
- A Dockerfile or an image for each app. Havn does not guess how to build code that has neither.

## What it does not do

Havn does not deploy compose files, does not use Docker Swarm, and has no image registry of its own to push to. It cannot move a database or a volume from one server to another, and it does not limit who may open an app. Every app needs a `web` process that answers HTTP, even if its real work happens in the background.

All that is missing, and what was never tried, is listed in [What Havn does not do](limits.md).

Next: [try Havn on your own computer](try-havn.md), or [install it on a server](install.md) and [deploy your first app](first-app.md).
