# Security

What Havn protects and how, which ports are open, what is not encrypted, and what is left to you.

## What you have to do

Havn cannot do these for you:

- **Store a copy of the encryption key** somewhere else than on the server, away from the backups. See [Back up Havn itself](backup-havn.md#store-a-copy-of-the-encryption-key).
- **Limit who can be root or use Docker** on every server. Whoever can has [everything](#what-access-to-docker-means).
- **Protect the backup target.** Most of what is there is not encrypted.
- **Encrypt the server's disk**, if somebody could get hold of it.
- **Set up a firewall** that lets in only what you need, and keep the operating system and Docker up to date.
- **Make a second passkey**, and invite a second admin, so that a lost device does not lock you out. See [People and signing in](people.md#have-more-than-one-passkey).
- **Give programs their own token**, with a scope and an end date. See [Tokens](tokens.md).

## Which ports are open

| Port | What for | Reachable from |
|---|---|---|
| 80 and 443 | Havn's proxy: your apps, the web UI, and object storage if it has an address | Everywhere |
| 7080 | The web UI and the API, without https | The server itself |
| 7090 | Object storage, once it is switched on | The server itself |

That is so after an installation with [the installer](install.md). The [settings](settings.md) can change it.

An app's port is only open on its own server's loopback address, and visitors reach it through the proxy. The port of a database is not open anywhere: a database is on a private network with the apps that are linked to it.

[Other servers](servers.md) need no open port. Their agent connects to Havn, over https.

Havn itself connects to the places you name: image registries, Git servers, DNS providers, mail servers, chats and backup targets. It also connects to Let's Encrypt for certificates, to the name servers of your domains, and to where its updates are published. If [image scanning](image-scanning.md) is on, the scanner fetches its list of known holes.

## What access to Docker means

> [!WARNING]
> Whoever may use Docker on a server is root there. That is so for everybody in the group `docker`, and for every container that was given Docker's socket.

They can read the secrets of every running app with `docker inspect`, since an app gets them as environment variables. They can also read Havn's encryption key.

Havn itself runs as root, because it needs Docker and ports 80 and 443. It never gives a container of yours extra privileges, a folder of the server or Docker's socket.

**Do not run code you do not trust beside apps that matter.** Apps that use the same database share a Docker network, and apps without a database share Docker's default network. On one network, containers can reach each other. Do not count on separate networks to keep apps apart either: with Docker Desktop, an app reached a container of another app although the two shared no network. That was not tried with Docker on a Linux server.

## Who can do what

People sign in with a passkey, so there is no password to steal or to guess. Havn stores only its public half. After five failed attempts in a row from one address, nothing is tried from there for five minutes. Over IPv6 the whole network (/64) counts as one address.

**Everybody who signs in is an admin**, and can do and see everything. There are no roles and no teams, so invite only people you trust with all of it. See [People and signing in](people.md).

Programs sign in with a [token](tokens.md), which can be limited to reading, or to deploying certain apps. With a token that has full access, most of what deletes or stops something waits until a person approves it. Commands in containers wait only if the token is for an AI agent. The operator's token in `/etc/havn/havn.env` may do everything, and nothing it sends waits. Only root can read that file.

Every change is written to the [audit log](audit-log.md), with who made it and from where. Havn only ever adds to it. Somebody with root on the server can still change the file.

[Rules](rules.md) can hold deploys back: only images from certain registries, a second admin for production, or no image in which [the scanner](image-scanning.md) finds a secret or a critical hole. A fresh installation has only **No privileged containers** switched on.

## What is locked with the encryption key

- variables that are marked as secret
- passwords of databases, and the keys of object storage
- credentials for registries, Git servers, DNS providers, mail servers, chats and backup targets
- private keys of certificates
- Havn's own backups

The key is in the file `havn.key`, beside the rest of Havn's data. So secrets are safe in a copy that does not have that file, such as a backup of Havn. They are not safe from somebody who can read the whole disk.

Tokens, invitation links and deploy hooks are stored as a hash only. That is why each is shown once.

## What is not encrypted

- ordinary variables, and the names of apps, people and domains
- the audit log, logs and figures. If an app prints a secret, it is in the logs
- databases, volumes and buckets, and the code that was pushed to Havn
- backups of databases and volumes and copies of buckets, on the server and at the backup target

On the server, only root can read Havn's data directory.

## What is encrypted on the way

- **Visitors** reach apps over https as soon as an app has [a certificate](https.md). Between the proxy and an app on the same server it is plain HTTP.
- **Other servers** are connected over https, and what goes to their apps goes through that connection.
- **Backups** travel over SFTP, or over https if the endpoint of the S3 storage begins with `https://`.
- **The web UI** is reached over https at its public address. Without one, it answers on the server only, and you reach it through SSH.

Never open Havn over plain HTTP from another computer: a token or a session can then be read on the way.

## What Havn does not do

It has no single sign-on, does not limit who can open an app, does not filter requests or limit how many there are, and does not separate the apps of different customers. The rest is in [What Havn does not do](limits.md).
