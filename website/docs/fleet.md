# Servers and containers

See what runs where and how busy it is, look inside a container, and free disk space.

## See everything at once

**Fleet** is the first page of the web UI ([in the demo](demo:/)). It has a card for each server with its CPU, memory and disk, and below them a table of all containers. Those that restart, that Havn cannot see, or that run close to a limit are at the top. A meter changes its colour at 60% of the limit, and again at 85%. Until you have an app, the page shows your first steps instead.

![The Fleet page: three servers with their CPU, memory and disk, and a table of containers.](../pictures/fleet.png)

- **Filter** finds containers by their name, app, process or server.
- **In trouble** leaves out all that run well.

If a container has nowhere to run, a notice at the top names the app. The container starts as soon as a server has room, and nothing that runs is stopped for it. To make room, lower the [limits](processes.md#set-the-bounds-and-limits) of a process, stop an app you do not need, or [add a server](servers.md).

On the command line:

```sh
havn fleet             # servers and containers, with their load
havn servers:list      # the servers alone, and whether each reports
```

## Look at a server

Press **Open** on its card, or go to **Admin > Servers** and press its name. The page of a server ([one in the demo](demo:/nodes/tor-2)) shows:

- its figures now, how long it has run, and when its disk will be full if that is soon;
- **What runs here**: the containers, and the server's own programs beside them, sorted by CPU, memory or name. Havn only shows those programs and does not touch them;
- **Disks**, and what could be deleted there;
- **Temperatures**, where the server reports them together with a limit;
- **Hardware and system**;
- **What happened here**: moves, clean-ups, and times when the server did not report.

The state is one of these:

| State | What it means |
|---|---|
| Ready | It takes new containers |
| Takes nothing new | Somebody closed it. What runs there goes on |
| Being emptied | Its containers are moving to other servers |
| Not reporting | Havn does not hear from it. The figures are the last ones it sent, in grey, and its containers are "unknown" |

What you can do about each is in [Add and remove servers](servers.md). Havn does not reboot servers, and it neither installs updates of the operating system nor shows which are waiting.

## Free disk space

Images of old releases and what is left of builds fill the disk over time. Havn cleans them up by itself when it has to, and you can do it at any time.

**Disk space** under **Admin > Servers** ([in the demo](demo:/admin/nodes)) shows how full each server is and how much can be removed.

### Let Havn do it

Once a server's disk is 85% full, Havn removes what nothing uses. If the disk is still that full an hour later, it does so again. **What happened here** on the page of the server says what went and how much that freed.

- **Removed:** images of old releases, containers that Havn made and does not use any more, and the build cache of Docker, whoever built with it.
- **Never removed:** volumes, anything a container uses, images that no app of Havn has used, and images of databases.

To change when it starts, or how many builds it keeps, press **Change the numbers** under **Disk space**. The switch **Clean up when a disk gets full** turns it off. Or:

```sh
havn servers:auto-clean                      # prints what is set
havn servers:auto-clean --from 80 --keep 10
havn servers:auto-clean off
```

If the disk stays full, the space is taken by something else: [databases, volumes, or Havn's own data](data-directory.md#what-takes-the-space). The [alert](alerts.md) **Disk filling** tells you when a disk will be full within 30 days.

### How many builds are kept

No registry has the images that Havn built from your code. Havn keeps the newest 5 of each app that were live, so that you can [go back to them](deploys.md#roll-back). Once an older one is removed, nobody can roll back to its release: deploy that code again instead. The number, from 1 to 50, holds for cleaning up by hand too.

### Do it yourself

On the page of the server, under **Disks**, the part **Space that can be given back** has three rows. Press **See and remove** beside one to see what would be deleted, then **Remove them**. Or, for all three at once:

```sh
havn servers:clean-up tor-1          # says what would go
havn servers:clean-up tor-1 --yes
```

| What | What you lose |
|---|---|
| **Unused images** | A rollback to such a release has to pull its image again. If Havn built it, there is no going back to that release |
| **Build cache** | The next builds take longer |
| **Stopped containers** | Log lines that were in them alone. Those that Havn has collected stay |

Some images are kept: those that a container uses, those of the live release of an app, also while it is stopped, and the newest builds of each app. All others are deleted, also images that you pulled yourself and that Havn had nothing to do with. Of the stopped containers, only those that Havn made are deleted. Images share parts with each other, so the disk can get back less than their sizes add up to.

### Delete a volume that nothing uses

**Volumes nothing uses**, also under **Disks**, lists volumes that belong to no app, no database and no container. They hold data, so they are never deleted with the rest. Press **Delete** beside one, type its name and press **Delete the volume**.

> [!WARNING]
> The data is gone for good. Havn has no backup of such a volume.

You can delete the volume `havn-scanner`: it holds the list of known holes for [image scanning](image-scanning.md), which Havn fetches again when it is needed.

## Look at a container

Press the name of a container anywhere. Its name says what it is: `shop-web-r31-0` is the first container of the process `web` of `shop`, from release 31. The next one ends in `-1`.

**Figures** shows its CPU and memory against its limits. **Live** is the last minute; the others go from **1 h** to **13 mo**. **Earlier** and **Later** move through time, and **Go to a date and time** takes you to a moment. Starts, restarts and deploys are marked, so you can see what changed when. The figures belong to this one container, and are deleted when the next deploy replaces it.

If it was restarted, a notice at the top says how often, and its last exit code. 137 means that it used more than its memory limit and was killed: [give the process more](processes.md#set-the-bounds-and-limits). **What happened to it** lists its start, its last restart and the deploy it came with.

The card **Inside** has four tabs:

- **Logs**: the newest lines of this container. [Logs](logs.md) has those of the whole app, and a search.
- **The one before**: what the container in its place wrote under the release before, as long as that is among the newest lines of the app.
- **Inspect**: its image, command, limits and volumes. The values of variables are hidden.
- **Terminal**: runs a command in it.

### Run a command in a container

1. Open the container, card **Inside**, tab **Terminal**.
2. Type a command, such as `ls -l /app`, and press **Run**.

You get what it printed, up to 64 KiB, and its exit code. It runs as the user the app runs as. The image has to have a shell, and a command has at most 500 characters. This is not a session: each command starts anew, and cannot ask you anything.

Havn waits 30 seconds for the command. After that it says so and shows what was printed until then, but the command may still be running in the container.

What a command changes in the container outlives a restart, but is gone with the next deploy, unless it is on a [volume](volumes.md). The command goes into the [audit log](audit-log.md) with your name, so do not type passwords. What it prints is shown to people only, never to [tokens](tokens.md), and is gone when Havn restarts.

For a task that takes longer or uses much memory, start [a one-off command](jobs.md#run-a-command-once) instead. It gets a container of its own.
