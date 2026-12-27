<div align="center">

<img src="website/style/icon.svg" alt="" width="72">

# Havn

**Push your code. It runs on a server of your own.**

Havn turns a Linux server with Docker into a platform for your apps: deploys, databases, storage, certificates, backups and alerts, from one program that you install yourself.

[**Try the demo**](https://theoistic.github.io/Havn/demo/) &nbsp;·&nbsp; [Install](https://theoistic.github.io/Havn/docs/install/) &nbsp;·&nbsp; [Documentation](https://theoistic.github.io/Havn/docs/what-is-havn/) &nbsp;·&nbsp; [Website](https://theoistic.github.io/Havn/)

[![check](https://github.com/Theoistic/Havn/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/Theoistic/Havn/actions/workflows/check.yml)

</div>

[![The Fleet page of Havn: three servers with their CPU, memory and disk, and a table of the containers that run on them.](website/pictures/fleet.png)](https://theoistic.github.io/Havn/demo/)

## Why Havn

- **One program.** The web UI, the API, the reverse proxy and the command line are a single binary. It runs beside Docker and keeps what it knows in one folder.
- **Deploys that wait until they work.** A new release starts beside the old one and gets visitors only once it is healthy. If it fails, the old one goes on serving. Going back is one button.
- **Data is part of it.** PostgreSQL, MySQL and Redis with nightly backups that Havn tests by restoring them, volumes, and object storage that speaks S3.
- **Made for people and AI agents.** Agents connect over the Model Context Protocol (MCP), within the limits of a token. What could destroy something waits until a person approves it.

## What it does

| | |
|---|---|
| **Deploy** | [`git push`](https://theoistic.github.io/Havn/docs/git-push/), [a repository on GitHub or GitLab](https://theoistic.github.io/Havn/docs/git-repositories/), or [a container image](https://theoistic.github.io/Havn/docs/images/), with [migrations](https://theoistic.github.io/Havn/docs/release-command/) and [image scanning](https://theoistic.github.io/Havn/docs/image-scanning/) |
| **Install** | [15 ready programs](https://theoistic.github.io/Havn/docs/marketplace/), such as WordPress, Nextcloud, Grafana and n8n, each with the database, volumes and passwords it needs |
| **Serve** | An address for every app from the start, [your own domains](https://theoistic.github.io/Havn/docs/domains/), and [certificates](https://theoistic.github.io/Havn/docs/https/) from Let's Encrypt |
| **Run** | [Web processes and workers](https://theoistic.github.io/Havn/docs/processes/), [scheduled jobs](https://theoistic.github.io/Havn/docs/jobs/), [variables and secrets](https://theoistic.github.io/Havn/docs/variables/) |
| **Keep** | [Databases](https://theoistic.github.io/Havn/docs/databases/), [volumes](https://theoistic.github.io/Havn/docs/volumes/) and [buckets](https://theoistic.github.io/Havn/docs/object-storage/), with [backups](https://theoistic.github.io/Havn/docs/backup-targets/) to S3 storage or SFTP |
| **Watch** | [Every server and container](https://theoistic.github.io/Havn/docs/fleet/), [logs](https://theoistic.github.io/Havn/docs/logs/), [alerts](https://theoistic.github.io/Havn/docs/alerts/), [analytics](https://theoistic.github.io/Havn/docs/analytics/), and [advice](https://theoistic.github.io/Havn/docs/advisor/) on how much CPU and memory an app needs |
| **Control** | [Passkeys](https://theoistic.github.io/Havn/docs/people/), [scoped tokens](https://theoistic.github.io/Havn/docs/tokens/), [rules for deploys](https://theoistic.github.io/Havn/docs/rules/), and an [audit log](https://theoistic.github.io/Havn/docs/audit-log/) of who changed what |
| **Grow** | [More servers](https://theoistic.github.io/Havn/docs/servers/), which need no open port of their own |

## See it in use

Give an app a remote, and push:

```sh
git remote add havn https://shop@havn.example.com/git/shop.git
git push havn main
```

Havn builds the Dockerfile, starts the new release, and moves visitors over when it is healthy. The terminal shows how it goes, and so does the web UI:

![A deploy in the web UI: its seven steps, its log, and how many requests go to the new release.](website/pictures/deploy.png)

The same from the command line, or from CI:

```sh
havn deploy shop --image ghcr.io/acme/shop:1.4.2 --wait
havn ps:scale shop web=3
havn rollback shop v3
havn market:install wordpress blog --wait
```

There is also an [HTTP API](https://theoistic.github.io/Havn/docs/http-api/), and [tools for AI agents](https://theoistic.github.io/Havn/docs/ai-agents/).

## Get started

**In your browser.** The [demo](https://theoistic.github.io/Havn/demo/) is the real web UI on a simulated cluster. Press anything: nothing leaves your browser.

**On your own computer.** Download the program for Linux or Windows from [Releases](https://github.com/Theoistic/Havn/releases/latest). It is one file and needs no other. Name it `havn`, on Linux make it executable with `chmod +x havn`, and run it in its folder:

```sh
./havn server --proxy --proxy-http 127.0.0.1:8080 --proxy-https 127.0.0.1:8443
```

This runs Havn with the Docker you have. It prints a link that makes you the first admin. [Try Havn](https://theoistic.github.io/Havn/docs/try-havn/) has the details, and a way to run it without Docker.

**On a server.** You need Linux with systemd and Docker, ports 80 and 443, and two DNS records. The [installation guide](https://theoistic.github.io/Havn/docs/install/) goes from an empty server to a Havn you can sign in to, and [your first app](https://theoistic.github.io/Havn/docs/first-app/) goes on from there.

## Status

Havn is at version 0.1, and young. It is tested against real Docker and real databases, but not yet with every outside service it can use. Before you rely on it, know that:

- visitors of all apps come in through the first server, so if that is down, no app can be reached;
- everyone who signs in is an admin: there are no roles or teams;
- compose files, Docker Swarm and Podman are not supported.

[What Havn does not do](https://theoistic.github.io/Havn/docs/limits/) is the whole list, with what was tested and how.

## Contributing

Havn is written in Rust, the web UI included. [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and extend it, and [docs/architecture.md](docs/architecture.md) how it fits together. Found a bug, or missing something? [Open an issue](https://github.com/Theoistic/Havn/issues).

## Licence

A licence has not been chosen yet.
