# Install Havn on a server

From an empty Linux server to a Havn you can sign in to, with a certificate and a wildcard address for your apps.

## What you need

- **A Linux server** with systemd, on which you can be root. The quickest way is [a new server with Ubuntu](#set-up-a-new-server), such as a droplet at DigitalOcean.
- **Ports 80 and 443** open to the internet. Visitors and Let's Encrypt come in there. Havn needs no other open port; keep your own way in, such as SSH.
- **Two DNS records** that point at the server's public address:

| Name | Type | Value |
|---|---|---|
| `havn.example.com` | A | `203.0.113.10` |
| `*.apps.example.com` | A | `203.0.113.10` |

The first name is where you open Havn. The second is a wildcard: it makes every app reachable as `<app>.apps.example.com`. Havn answers over IPv6 as well if the server has an IPv6 address. To be reached that way, add AAAA records with that address. Otherwise make none: Havn gets a certificate only when every address of a name is this server's.

If you have no domain yet, you can [install without one](#install-without-a-domain) and open Havn over SSH.

## Set up a new server

A new server can install Havn by itself the first time it starts. This is made for Ubuntu and Debian on an x86-64 processor, and it installs Docker and git too. For another system, or a server that is in use already, go on at [Get the archive](#get-the-archive).

At DigitalOcean:

1. Create a droplet with **Ubuntu 24.04 (LTS)**, at least 2 GB of memory, and your SSH key.
2. Under **Additional Options**, switch on **Startup scripts** and paste this, with your own two names:

   ```sh
   #!/bin/sh
   curl -fsSL https://github.com/Theoistic/Havn/releases/latest/download/setup.sh |
       sh -s -- --url https://havn.example.com --apps apps.example.com
   ```

   [Run the installer](#run-the-installer) says what the two options are.
3. Create the droplet, and point [the two DNS records](#what-you-need) at the address it gets. Havn looks for them every minute.
4. After some minutes, read what the script did:

   ```sh
   ssh root@203.0.113.10 tail -n 20 /var/log/cloud-init-output.log
   ```

   At the end is the link with which you [become the first admin](#become-the-first-admin).

Other providers have the same field, often called user data or cloud-init. On a new server that runs already, run the two lines that begin with `curl` as root.

The script finds the server's public address by itself. If it says that the server does not know it, add `--address` with the address. It always installs the newest release.

> [!WARNING]
> Put no passwords or tokens into a startup script. At many providers every program on the server can read it, also those in containers.

To have more servers ready in advance, make a snapshot of a droplet before Havn is on it, not after: two servers made from one Havn would have the same key and the same data.

## Get the archive

Download `havn-<version>-linux-x86_64.tar.gz` from [Havn's releases](https://github.com/Theoistic/Havn/releases). The server also needs:

- **Docker**. Follow [Docker's own instructions](https://docs.docker.com/engine/install/).
- **git**, if Havn is to build your code. Without it Havn can only run images that are built elsewhere.

Then go on at [Run the installer](#run-the-installer).

## Build the archive

You can also make the archive yourself, from [its source on GitHub](https://github.com/Theoistic/Havn). You have to for a processor other than x86-64.

Do this on the server, or on another Linux computer with the same kind of processor and a system that is not newer than the server's. You need [Rust](https://rustup.rs):

```sh
apt install build-essential git pkg-config libssl-dev  # on Debian and Ubuntu, as root
git clone https://github.com/Theoistic/Havn.git
cd Havn
cargo xtask package
```

On another Linux, install a C compiler, `git`, `pkg-config` and OpenSSL's headers in place of the first line.

The archive is `target/package/havn-<version>-linux-<processor>.tar.gz`. In it are the program, the installer `install.sh`, the files that make Havn a service, and an example of the settings.

## Run the installer

Copy the archive to the server and unpack it there. The name of yours has another version or processor in it:

```sh
scp havn-0.1.0-linux-x86_64.tar.gz root@203.0.113.10:
ssh root@203.0.113.10
tar -xzf havn-0.1.0-linux-x86_64.tar.gz
cd havn-0.1.0-linux-x86_64
```

Then, as root and with your own names and address:

```sh
./install.sh --url https://havn.example.com --apps apps.example.com --address 203.0.113.10
```

| Option | What it is |
|---|---|
| `--url` | Where people open Havn. Use https. Passkeys belong to this name, so it cannot be an IP address. |
| `--apps` | What the address of every app ends in. |
| `--address` | The public address of this server. Havn needs it to see whether a name points here before it asks for a certificate. |

The installer starts Havn, waits until it runs, and prints a link that begins with your address and `/#link=`.

It stops with a sentence that says why if you are not root, if the server does not run systemd, or if Docker is missing or does not answer. If Havn does not start within a minute, it shows the end of the log.

## Become the first admin

1. Wait about a minute. Havn first gets the certificate for its own address from Let's Encrypt. Until then your browser cannot open the link, and `http://havn.example.com` says "Not ready yet".
2. Open the link that the installer printed. It works once, within an hour.
3. Type your name, your email and a name for the passkey, such as the device it is on. Press **Make my passkey**. A passkey takes the place of a password: your browser asks for your fingerprint, your face, your PIN or a security key.

You are signed in. The next time, open `https://havn.example.com` and press **Sign in with a passkey**. Invite others under **Admin > People**; [People and passkeys](people.md) says how.

### If the link does not work

**It is too old.** Restart Havn on the server and look for a new one in its log:

```sh
systemctl restart havn
journalctl -u havn -n 30
```

**It does not open after some minutes.** Then port 80 is closed, or the name does not lead to the address you gave as `--address`. The same log says where the name leads instead, or what Let's Encrypt answered. See also [the address of Havn itself](https.md#the-address-of-havn-itself).

## Copy the key to a safe place

Havn locks every secret it stores, and the backups of its own data, with one key. On the server, as root, write it to a file:

```sh
havn key:export --config /etc/havn/havn.toml > havn-recovery-key.txt
```

Copy that file off the server, to where you keep passwords, and delete it on the server. Then [set up backups of Havn itself](backup-havn.md).

> [!WARNING]
> Do this before you put anything on Havn that you want to keep. If the server is lost and you have no copy of the key, nobody can open the backups.

Havn is ready now: [deploy your first app](first-app.md). The rest of this page is for later.

## Know what is where

| Place | What it is |
|---|---|
| `/usr/local/bin/havn` | The program |
| `/etc/havn/havn.toml` | The [settings](settings.md) |
| `/etc/havn/havn.toml.example` | Every setting, explained |
| `/etc/havn/havn.env` | The token of the command line on this server. Only root can read it. |
| `/etc/systemd/system/havn.service` | The service. It starts with the server, and again whenever Havn ends. Its log is in `journalctl -u havn`. |
| `/var/lib/havn` | Everything Havn knows: [the data directory](data-directory.md) |

## Change a setting

The installer writes its three options into `havn.toml` the first time and never again. To change them later, or to set the time zone, which is UTC at first, edit that file and restart Havn:

```sh
systemctl restart havn
```

Requests under way get ten seconds to finish. The containers of the apps keep running, but nobody reaches them until Havn is back, some seconds later.

Before you change the name in `public_url`, read [Change the address of Havn](#change-the-address-of-havn).

## Use the command line on the server

As root, with the token that the installer made:

```sh
export HAVN_TOKEN=$(. /etc/havn/havn.env; echo $HAVN_BOOTSTRAP_TOKEN)
havn apps:list
```

This token may do everything, at once and without asking. For your own computer or for CI, make [a token of its own](tokens.md) and set `HAVN_URL` to `https://havn.example.com`.

## Install without a domain

Leave out all three options. Havn then answers at `http://localhost:7080` on the server alone. Open a way there from your own computer, and leave it open:

```sh
ssh -L 7080:127.0.0.1:7080 root@203.0.113.10
```

Now `http://localhost:7080` in your browser is Havn on the server. Apps have no public address this way.

## Change the address of Havn

Change `public_url` in `havn.toml` and restart Havn. To move from `localhost` to a domain, set `app_suffix` and `public_address` too, and make the two DNS records.

A passkey only works at the name it was made for. After the change nobody can sign in with the passkeys there are, and Havn says so in its log. Whoever has root makes a link for each admin, with which they make another passkey: [Get back in without a passkey](people.md#get-back-in-without-a-passkey) says how. The old passkeys stay, and work again if you change the name back.

## Update or remove Havn

To update, see [Update Havn](updates.md).

To remove Havn, delete your apps and databases in it first. Containers that you did not delete there keep running until you remove them with `docker`. Then stop the service and delete the files in [the table above](#know-what-is-where):

```sh
systemctl disable --now havn
```

Images stay in Docker.

## On Windows

There is no installer for Windows. `havn.exe server --proxy` runs there with Docker Desktop, and you can have it started by the Task Scheduler or another service manager. Choose one that starts Havn again when it ends. Nobody has run Havn on a Windows server yet.
