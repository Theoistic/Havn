# Add and remove servers

Run apps on several servers, empty one for maintenance, and know what to do when one is silent or gone.

One server is enough for Havn. Add more when apps need more room, or so that an app goes on when one of the servers it runs on fails.

Havn itself stays on the first server. All visitors come to that server, and Havn passes their requests on to the server that has the container. So if Havn's own server is gone, no app can be reached, wherever it runs. More servers do not help against that: [back up Havn](backup-havn.md), so that you can [restore it on a new server](restore-havn.md).

## Add a server

You need:

- A server with Linux and systemd, Docker Engine 24 or newer, the package `ca-certificates`, 2 GiB of free memory, and a clock that is in sync. It has to reach Havn on port 443. Nothing has to be able to reach it.
- The same kind of processor as Havn's server, for example x86-64 on both. An image that Havn built on one kind does not run on another.
- The archive of Havn, unpacked on the new server, in the version that runs on Havn's server. See [Get the archive](install.md#get-the-archive).
- Havn at an https address (`public_url` in the [settings](settings.md)) that the new server can reach. Everything passes over that connection, so Havn refuses plain http.

Then:

1. Go to **Admin > Servers** ([in the demo](demo:/admin/nodes)), and under **Add a server** press **Make a join token**. Or run `havn servers:token` with [the operator's token](tokens.md#use-the-operators-token), the one that `install.sh` made. Other tokens cannot let a server in.
2. On the new server, in the folder of the archive, run the command that you are shown:

   ```sh
   echo <join token> | sudo ./install.sh --join https://havn.example.com
   ```

The server shows up in the list within a few seconds and takes containers at once. Havn calls it by its host name. For another name, add `--name tor-2` to the command. A name has up to 63 letters, digits, dots, dashes and underscores.

The token lets one server in, once, within 24 hours, and a new token ends the one before. Until it is used, whoever has it can add a server, so treat it like a password. To keep it out of the history of your shell, leave out the `echo`: the installer then asks for it.

If the join fails, nothing is installed. If the server joined, but its agent does not reach Havn within a minute, the installer says so, and the agent goes on trying. The agent is the part of Havn that runs on the other servers.

### What is installed

| Where | What |
|---|---|
| `/usr/local/bin/havn` | The program |
| `/etc/systemd/system/havn-agent.service` | The service `havn-agent`, which connects to Havn |
| `/var/lib/havn-agent` | What the agent signs in with |

The log of the agent:

```sh
journalctl -u havn-agent
```

## Know where containers go

- A new container goes to the server that has the fewest of its process, and among equals to the one with the most free memory. So with two servers, two replicas of `web` run on one each.
- A process with a [volume](volumes.md) stays on the server of the volume. An app that uses a [database](databases.md) runs on the server of the database.
- What runs already is not moved to a new server, and Havn does not even out the load. New containers come with the next deploy, or when you [scale the app](processes.md).
- A server takes a container only if the container's memory limit still fits there. The limits of all that runs there count in full, whether the memory is used or not.
- Each server pulls images from a registry itself, with the account you gave Havn. An image that Havn built is copied to it from a server that has it, once for each release.

## Take a server out of use for a while

For maintenance, move the containers of a server to the others. From then on nothing new goes there either, until you open it again.

```sh
havn servers:empty tor-2          # says what would move and what would not
havn servers:empty tor-2 --yes    # moves it, and closes the server
havn servers:open tor-2           # takes containers again
```

In the web UI these are **Move containers away** and **Place containers here again**, on the page of the server. They are also under **Actions** in the list at **Admin > Servers**, where the second is **Place again**.

To close a server without moving what runs there, press **Stop placing containers here**, or **Stop placing** in the list. Or run `havn servers:close tor-2`.

Emptying moves two containers at a time. For each, a new one starts on another server and has to stay up before the old one stops, so visitors notice nothing. Both run for some seconds, also those of background processes.

These stay, and go on running there:

- containers with a volume, and databases. Havn cannot move either;
- apps that use a database on that server;
- containers for which no other server has room;
- containers whose replacement did not come up.

**What happened here** on the page of the server names them and says why, and so does `havn servers:history tor-2`. If you then reboot the server, they are down until it is back.

Emptying is refused while a deploy uses the server. To call off an emptying that is under way, open the server again.

Havn cannot reboot a server: do that yourself, over SSH or in the console of whoever hosts it. Afterwards its databases start with Docker, and Havn starts the other containers.

## Deal with a server that is silent

When a server has not reported for 60 seconds, the alert **Server not reporting** is raised. Its containers are shown as "unknown", because they may well be running. Havn starts none of them elsewhere by itself.

**First find out what is wrong**, in the console of whoever hosts the server. If the server or its connection comes back, everything goes on as it was. If only Docker hangs there, visitors still reach the containers, as long as the agent is connected.

**If it will take long**, start what it ran on the other servers. On its page, under **What you can do**, press **Start its containers elsewhere**, then **Start them elsewhere**. Or:

```sh
havn servers:give-up tor-2          # says what would start elsewhere
havn servers:give-up tor-2 --yes
```

Know before you do:

- If the server runs and only its connection is down, there are two copies of each container until it is back. That matters for a process that must run only once.
- Scheduled jobs and one-off commands that were under way there count as lost. They are not run again.
- Processes with a volume, databases, and apps that use those databases do not start elsewhere.
- An image that Havn built and only that server has cannot be fetched. Deploy the app again.

If the server comes back later, its containers serve visitors again. They stop two at a time, once the app has all its replicas without them.

**If it is gone for good**, remove it.

## Remove a server

> [!WARNING]
> Databases and volumes do not move. The databases on the server stop, and the data stays on its disks. Before you remove a server, take [backups of its databases](database-backups.md) and [volumes](volume-backups.md).

To have the data on another server:

- **A database:** close the server first, so that a copy goes to another one. Then [restore the backup as a copy](database-backups.md#as-a-copy), and point the apps at it.
- **A volume:** once the server is removed, delete the volume in Havn, which takes it off the record. Its process can then run on any server, and you restore the backup [into a new volume](volume-backups.md#into-a-new-volume).

To remove the server, press **Remove from the cluster** on its page, or **Remove** under **Actions** in the list. Or:

```sh
havn servers:remove tor-2          # says what would move and what would not
havn servers:remove tor-2 --yes
```

A server that reports is emptied first, as above. What fits on no other server then stops. If something is left that you were not told of before, such as a container whose replacement did not come up, the server is not removed, and its history says why.

A server that has been silent for a minute is removed at once, and Havn cannot tell it to stop anything. If it may still run, shut it down yourself, or there are two copies of its containers.

Images that Havn built and only this server has go with it. You can no longer roll back to a release with such an image. An app that had nowhere to go, or was stopped, may have lost its image this way: deploy it again.

The server Havn runs on cannot be removed. To move Havn, [restore a backup of it](restore-havn.md) on another server.

The agent of a removed server is refused from then on. To delete it, run this there as root:

```sh
systemctl disable --now havn-agent
rm -r /etc/systemd/system/havn-agent.service /usr/local/bin/havn /var/lib/havn-agent
```

## Bring a server back under its old name

[Make a new join token](#add-a-server) and join again with the same name. Havn first looks on the disks of the server for the databases and volumes it had there, and starts nothing until it has an answer. The history says "Found on its disks" or "Not on its disks" for each.

What is found is used again. What is not there, because it is another computer or has a new disk, is marked as lost. Havn makes nothing empty in its place:

- **A database:** restore the newest backup as a copy, link the apps to the copy, and delete the lost one. See [Back up and restore databases](database-backups.md).
- **A volume:** [restore a backup over it](volume-backups.md#over-a-volume), or delete it to let the app start without it.

If Havn built the image of the app and it went with the server, the restore of the volume asks for a deploy first. That deploy builds the image, and then fails because the volume is lost. Now restore the volume, and deploy once more.

## Update the agents

[Updating Havn](updates.md) does not update the other servers. After each update of Havn, run the installer of the new version on each of them, without options:

```sh
sudo ./install.sh
```

The containers there go on meanwhile. An agent that is too old is refused, and its server shows as not reporting: [Update the other servers](updates.md#update-the-other-servers) says when.

## Know the limits

- Havn does not move databases, volumes or itself to another server.
- A server with Windows can join by hand, with the commands that the page shows under **Windows**. It gets apps only if Havn itself runs on Windows as well. There is no service for its agent, and it cannot build images.
- What was tried, and with how many servers, is in [What Havn does not do](limits.md).
