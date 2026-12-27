# When something does not work

Find your problem by what you see, and what to do about it.

## Where to look first

1. **Attention**, in the menu, lists what Havn itself has noticed, with a way to the page concerned ([in the demo](demo:/attention)).
2. **The page of the app, database or server** says at the top what is wrong with it.
3. **Havn's own log** is on its server:

   ```sh
   sudo journalctl -u havn -n 100    # the newest 100 lines
   sudo journalctl -u havn -f        # follows it
   ```

4. **Admin > Audit log** shows who changed what, and when.

## An address of an app shows an error

If the page has the word "Havn" at the bottom, the answer comes from Havn's proxy and not from the app.

| Page | What it means | What to do |
|---|---|---|
| **Nothing here** | No app has this address | Check the name under **Domains** of the app |
| **Not ready yet** | This is the http address of Havn itself or of its object storage, and the certificate is still missing | Wait a minute. If it stays, see [The address of Havn itself](https.md#the-address-of-havn-itself) |
| **Not available right now** | No container of the app is ready | Look at **Overview** and **Logs** of the app. Is it stopped, or does it keep restarting? |
| **Bad gateway** | The app closed the connection, or could not be reached | Read the app's logs from that moment |
| **Gateway timeout** | The app did not begin to answer within 60 seconds | Do long work in [a process of its own](processes.md) |
| **Down for maintenance** | Somebody switched [the maintenance page](domains.md) on | Switch it off under **Scaling and health** |

If the browser finds no server at all, the DNS record is missing or wrong. If it waits until it gives up, a firewall closes port 80 or 443, or Havn is not running. If only the https address of an app fails and the http one works, its certificate is missing: see [When there is no certificate](https.md#when-there-is-no-certificate).

## A deploy fails

The release that was live goes on serving, or [starts again](deploys.md#stop-the-old-containers-first) if the app stops it first. Open the deploy: it says which step failed, and the end of the log often has the cause.

| Message | What to do |
|---|---|
| `… exited with code …` | The app ended by itself. Its last lines are in the log. Often a [variable](variables.md) is missing |
| The log says that a file or a database is locked or in use | The program cannot run twice at the same time. Have Havn [stop the old containers first](deploys.md#stop-the-old-containers-first) |
| `… failed its health check: GET … was answered with 404` | Set a path that the app answers. See [Health checks](health-checks.md) |
| `… failed its health check: GET … got no answer on …` | The app listens on another port, or only on `127.0.0.1` inside its container. It has to listen on `0.0.0.0` |
| `The new containers did not become healthy within … minutes.` | The app starts too slowly. Give it more time, as [Health checks](health-checks.md) says |
| `… could not be started: …` | Docker refused it. The rest of the message is Docker's |
| `No server has room for …` | See [No server has room](#no-server-has-room) |
| `The release command failed. …` | Check the database before you deploy again: Havn cannot undo what the command changed |

## No server has room

A new release starts beside the old one, so for a moment it needs its memory twice. Havn counts the memory that was promised to apps and databases, not what they use right now. The message says for each server why it was not chosen.

Lower the memory limit of a process that needs less, stop an app you do not need, or [add a server](servers.md). An app that [stops the old containers first](deploys.md#stop-the-old-containers-first) needs its memory only once, but nobody can use it during a deploy.

## You cannot sign in

| What you see | What to do |
|---|---|
| `Nobody can sign in yet. …` | Nobody is an admin yet. Open the setup link from Havn's log |
| `This setup link worked for an hour …` | Run `sudo systemctl restart havn`, and take the new link from the log |
| `Havn does not know this passkey. …` | Use the passkey you made for this Havn, or ask another admin to invite you again |
| `Too many failed attempts. …` | Wait five minutes |
| `Passkeys need a host name, …` | Open Havn by its name, not by its IP address |
| `Nobody can sign in at … yet: …` | The address of Havn was changed, and passkeys work only at the name they were made for. [Get a link](people.md#get-back-in-without-a-passkey) to make another |
| Your browser offers no passkey | You are at another address than the one it was made for. A new address of Havn needs new passkeys |

If nobody can sign in any more, see [Get back in without a passkey](people.md#get-back-in-without-a-passkey).

## The web UI does not open

On the server, look whether Havn runs:

```sh
sudo systemctl status havn
curl http://127.0.0.1:7080/api/health
```

If the second command prints a version, Havn works, and the way to it does not: check DNS, the firewall and the certificate. Meanwhile, the [command line on the server](install.md#use-the-command-line-on-the-server) works.

Your apps' containers keep running while Havn is down, but nobody reaches them through its proxy.

## Havn does not start

The log says why, in a line that begins with `error:`.

| Message | What to do |
|---|---|
| `… cannot listen on …`, `the proxy cannot listen for …` | Another program uses the port. `sudo ss -ltnp` shows which. Often it is another web server on 80 or 443 |
| `the container engine did not answer`, `container engine unavailable: …` | Start Docker: `sudo systemctl start docker` |
| `… is not right: …` | A mistake in `/etc/havn/havn.toml`. The message names it. See [Settings](settings.md) |
| `HAVN_BOOTSTRAP_TOKEN … is too short to be a secret, …` | Put an [operator's token](tokens.md#use-the-operators-token) of at least 16 characters into `/etc/havn/havn.env` |
| `another Havn runs on the data directory …` | Havn runs already, perhaps started by hand |
| `… is not a state file this version of Havn can read: …` | A newer Havn saved it. Install that version again. See [Update Havn](updates.md) |
| `the key file … is missing, …` | Put your copy of the key back as `/var/lib/havn/havn.key`. See [Back up Havn itself](backup-havn.md) |

## "Changes are unsaved"

Havn cannot write to its disk, and says so on its pages. What you did last is in its memory only. A command that you send at such a moment is answered with `The change was applied in memory but could not be saved. …`

> [!WARNING]
> Do not restart Havn while this is shown: what was not saved is lost then. Do not repeat your last command either, because it may have been carried out.

Havn's log has the reason. Mostly the disk is full: `df -h /var/lib/havn` shows it. [Make room](fleet.md#free-disk-space) and wait. Havn tries again by itself, and the message goes away once it has saved.

While it is shown, a deploy with a [release command](release-command.md) waits.

## A server does not report

Its containers are shown as **unknown**, because they may well be running. On that server, look at the agent:

```sh
sudo systemctl status havn-agent
sudo journalctl -u havn-agent -n 50
```

If the agent was refused because its version is too old, [update it](updates.md#update-the-other-servers). For everything else, see [Deal with a server that is silent](servers.md#deal-with-a-server-that-is-silent).

## Data is lost

| What was lost | Where to read on |
|---|---|
| A database, or what was in it | [Back up and restore databases](database-backups.md) |
| A volume, or files on it | [Backups of volumes](volume-backups.md) |
| Objects of a bucket, or the whole bucket | [Copies of buckets](bucket-copies.md) |
| A bucket, but its files are still on Havn's disk | [If a bucket cannot be read](object-storage.md#if-a-bucket-cannot-be-read) |
| Havn's server | [Restore Havn on a new server](restore-havn.md) |

## Backups fail

The alert **Backups failing** names what could not be backed up, copied or restored as a test, and why. See [the messages of backup targets](backup-targets.md#when-it-does-not-work), and [When a backup fails](backup-havn.md#when-a-backup-fails) for Havn's own.

If no backups are made at all on a Havn that you restored from a backup, it has not [taken over](restore-havn.md#have-it-take-over) from the old one yet.

## The command line is refused

| Message | What to do |
|---|---|
| `cannot talk to the Havn server: …` | Set `HAVN_URL` to the address of your Havn. Without it, `havn` looks on the computer it runs on |
| `no token was given: …` | Put one into `HAVN_TOKEN`. See [Connect](cli.md#connect) |
| `Havn does not know this token. …`, `The token … expired on …` | It was revoked, has expired, or is of another Havn. Make a new one under **Admin > Tokens** |
| `Outside what its token allows: …` | Use a token with a wider scope. See [Tokens](tokens.md) |
| `Waiting for a person to approve it, …` | Nothing was done yet. An admin decides on it under **Admin > People** |
| `the Havn server's answer was not understood, …` | Install the version of `havn` that your Havn has |
