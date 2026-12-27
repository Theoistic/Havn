# What Havn does not do

What is missing, what was never tried against the real thing, and what to know before you rely on Havn.

## If Havn's server is gone, no app can be reached

There is one Havn, on one server, and all visitors come through its proxy, also those of apps on other servers. While that server is down, nothing is reachable. Containers on other servers keep running, but nobody gets to them. There is no second Havn that takes over. If the server is lost for good, you [restore Havn on a new one](restore-havn.md) by hand.

While Havn restarts, for example for [an update](updates.md), your apps do not answer for some seconds either.

## What is missing

### Apps

| Not possible | What to do instead |
|---|---|
| Deploy from a compose file | Make [an app](apps.md) for each image, and a [database](databases.md). Several commands of one image are [processes](processes.md) of one app |
| Limit who can open an app | Let the app ask for a sign-in |
| Reach an app by anything but HTTP, https and WebSockets | Nothing: no other port of a container is opened |
| Push images to Havn | Use a registry, or let Havn [build the image](builds.md) |
| Volumes for Windows apps | Keep the files in [object storage](object-storage.md) |
| Follow [the advisor](advisor.md) automatically | Apply each piece of advice yourself |
| See slow requests as incidents, or what a release did to response times | [Analytics](analytics.md) shows errors and response times of each app |

### Databases, volumes and buckets

| Not possible | What to do instead |
|---|---|
| Move a database or a volume to another server | [Restore a backup there](servers.md#remove-a-server), or copy the data yourself |
| Restore a database to any moment | Only to the moment of [a backup](database-backups.md). One is made every night, and whenever you ask |
| Make a deleted database again from its backups | Load [the backup file](databases.md#delete-a-database) into a new one with the database's own tools |
| Test every week that the backups of a volume can be restored, as Havn does for databases | [Restore one into a new volume](volume-backups.md#into-a-new-volume) and look at it |
| Limit how large a volume gets | [Watch it](volumes.md#know-what-a-volume-does-not-do) yourself: no alert comes |
| Address a bucket by host name, as in `bucket.s3.example.com` | Use path style, as in `s3.example.com/bucket` |

### Servers

| Not possible | What to do instead |
|---|---|
| Even out the load between servers | [Empty a server](servers.md), or change the number of replicas |
| Reboot a server or start its services | Do it on the server. Havn notices when it is back |
| Update the agent of another server from the web UI | [Run the installer there](updates.md#update-the-other-servers) |

### Alerts

| Not possible | What to do instead |
|---|---|
| Phone calls, or somebody on call | Alerts go to [email and chats](alert-channels.md). A critical one is sent like any other |
| Announce planned work on a server, so that nobody is told | Press **Mute for a day** on the [alert](alerts.md) when it comes |

### Havn itself

| Not possible | What to do instead |
|---|---|
| Download Havn for a processor other than x86-64 | [Build it](install.md#build-the-archive) from [its source](https://github.com/Theoistic/Havn) |
| Install Havn from an ISO file or as a container | [Have a new server set itself up](install.md#set-up-a-new-server) |
| Update Havn from the web UI if you built it without a release key, or did not use the installer | [Update it by hand](updates.md#update-by-hand) |
| Roles, teams, single sign-on | Everybody who signs in is an admin. Programs get [tokens](tokens.md) with a scope |
| Move Havn itself to another server while the old one works | There is only [the restore](restore-havn.md), which is made for a server that was lost |
| Run on Podman or Docker Swarm | Only Docker is supported |

The [demo](demo:/) shows several of these as if they were there: compose files, limiting who can open an app, letting the advisor act by itself, restoring to any moment, people on call, planned work, reboots, updates of agents and slow requests.

There is no installer for Windows. Havn runs there with Docker Desktop, to try it or to develop. Nobody has run it on a Windows server.

## Never tried against the real thing

These parts were written from the documentation of others and tested against stand-ins. They may work the first time. Be there when you set one up, and read what the page answers.

| Part | What it was tested with | Not tried with |
|---|---|---|
| [The setup of a new server](install.md#set-up-a-new-server) | Ubuntu 24.04 and 26.04 and Debian 13 with cloud-init, in containers | A droplet at DigitalOcean, or another provider |
| Certificates | Pebble, the test server of Let's Encrypt | Let's Encrypt itself |
| DNS providers, for wildcard certificates | Servers that answer as the documentation says | Cloudflare, Route 53, deSEC, Gandi |
| Alerts to chats | The formats in the documentation | Slack, Mattermost, Microsoft Teams |
| Email | A real mail server, Mailpit, with encryption, a wrong password and a wrong certificate | A mail provider |
| Backups to S3 storage | Havn's own object storage and Versity's S3 gateway, over HTTP | Amazon, Backblaze, Hetzner or any other provider, or https |
| Backups to SFTP | OpenSSH, with a wrong key, a changed host key and a restore into an empty folder | Other SFTP servers |
| Several servers | Two servers | Three or more, or servers far apart |
| Windows | Docker Desktop, with Linux containers | Windows servers and Windows containers |

To try certificates without using up the limits of Let's Encrypt, see [Certificates and https](https.md).

## What was tried

On Linux and on Docker Desktop, against real Docker:

- apps with several processes and volumes, and builds from Git
- databases with their backups, restores and upgrades
- object storage
- Havn stopped by force in the middle of a deploy
- backups sent to another server and brought back

With two servers:

- an app that was built on one and ran on both
- emptying a server while visitors came and Havn restarted
- databases and volumes on the second server, with their backups
- a server that was cut off from the network and given up
- a Docker that no longer answered
- a server that joined again, with its disks and without them

## Behaviour that can surprise you

- [Rolling back](deploys.md) brings back the image and the variables of a release. The number of replicas, commands, limits and volumes stay as they are today.
- An app is stopped while a [database](database-backups.md) or [volume](volume-backups.md) it uses is restored over.
- A restart that gives an app a new database address, password or storage key is not held back by a [freeze or the rule about a second admin](rules.md).
- The commands of [processes](processes.md), [jobs](jobs.md) and the [release command](release-command.md) run in the image's shell, not through its entrypoint. Their text is shown on pages and in logs, so passwords belong in [secret variables](variables.md).
- A [token](tokens.md#choose-what-it-may-do) with **Full** access runs commands in the containers of your apps without waiting for a person, unless it is for an AI agent. An agent that may deploy an app does not wait for that, and what it deploys can read the secrets of the app.
- Two installations of Havn must never write to the same [backup target](backup-targets.md). One that was restored from a backup makes no backups by itself and writes nothing there until you say that it [takes over](restore-havn.md#have-it-take-over).
