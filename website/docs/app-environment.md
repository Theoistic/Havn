# What an app finds in its container

The variables, addresses, headers and limits an app runs with.

An app needs nothing made for Havn. An image that runs with `docker run` runs here too, if four things are right:

- Its [process](processes.md) `web` answers HTTP on the port in the variable `PORT`, on all interfaces: `0.0.0.0`, not `127.0.0.1`.
- It answers `/` with a status from 200 to 399, or another path that you [choose for its check](health-checks.md#change-the-check). Otherwise its deploy fails.
- It reads its settings from environment variables.
- It writes nothing to its own disk that it needs again, unless that folder is a [volume](volumes.md).

## The port

Havn sets `PORT` for the containers of `web`. It is the lowest TCP port that the image exposes with `EXPOSE`, or 8080 if it exposes none. An image that always listens on the port it exposes, as `nginx` does on 80, need not read it.

You cannot choose another number. If an image exposes several ports and the app listens on a higher one, make the app follow `PORT`.

[Background processes](processes.md), [jobs, one-off commands](jobs.md) and the [release command](release-command.md) have no `PORT`. Nobody connects to them.

On the server, the port appears on `127.0.0.1` under another number that changes. Only Havn's proxy uses it. No app is reachable from outside except through the proxy.

## The variables

These come from Havn. The rest are [the variables you set](variables.md).

| Variable | Example | When it is there |
|---|---|---|
| `PORT` | `8080` | In containers of `web` |
| `HAVN_APP` | `shop` | Always |
| `HAVN_PROCESS` | `web` | Always. It is `job` in a scheduled job, `command` in a one-off command, and `release` in the release command. |
| `HAVN_RELEASE` | `14` | Always. The number of the release, without the `v`. |
| `DATABASE_URL` | `postgres://shop_db:…@shop-db.db.havn.internal:5432/shop_db` | With a linked [PostgreSQL or MySQL database](databases.md#link-an-app) |
| `REDIS_URL` | `redis://default:…@shop-cache.db.havn.internal:6379/0` | With a linked Redis |
| `S3_ENDPOINT` | `https://s3.example.com` | With a linked [bucket](object-storage.md), as are all below |
| `S3_BUCKET` | `invoice-pdfs` | |
| `S3_REGION` | `us-east-1` | |
| `S3_ACCESS_KEY_ID` | `HAVN…` | |
| `S3_SECRET_ACCESS_KEY` | The secret of that key | |

With a bucket, the same values are also in `AWS_ENDPOINT_URL_S3`, `AWS_REGION`, `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, where Amazon's libraries look for them.

You cannot set `PORT` or a name that begins with `HAVN_` yourself.

If Havn cannot decrypt a secret, it starts the container without that variable and writes so to its own log.

## The request

Havn's proxy ends https and passes each request to a container over HTTP/1.1. The `Host` header is the one the visitor used. The proxy adds what the app can no longer see:

| Header | What is in it |
|---|---|
| `X-Forwarded-For`, `X-Real-IP` | The visitor's address |
| `X-Forwarded-Proto` | `https` or `http` |
| `X-Forwarded-Host` | The name the visitor opened |

The proxy removes these headers from what the visitor sent, and every other header that begins with `X-Forwarded-`, and `Forwarded`. So an app can trust them. With a CDN or another proxy in front of Havn, the address in them is that of the proxy, not the visitor's.

Many frameworks ignore these headers until you say that a proxy is in front. If an app sends visitors from https to https without end, or makes links with `http://`, look for that setting.

WebSockets work. Long answers and uploads are passed on as they come, without being collected first.

The app has 60 seconds to begin its answer, counted from the end of the request. After that the visitor gets the page "Gateway timeout". An answer that has begun may take as long as it likes. Do longer work in a [background process](processes.md).

## CPU and memory

| Container | CPU | Memory |
|---|---|---|
| A process, until you [change it](processes.md#set-the-bounds-and-limits) | 0.5 cores | 512 MiB |
| A job or a one-off command | 0.25 cores | As the app's first process, but at most 512 MiB |
| The release command | As `web` | As `web` |

A container that wants more CPU than that gets slower. One that wants more memory is killed, with exit code 137. It cannot use the server's swap instead, unless `docker info` on that server says `No swap limit support`.

Some runtimes look at the memory of the whole server when they decide how much to take. Tell them the limit.

## The disk

What a container writes to its own disk is gone with the container, and every deploy makes new ones. After a restart or a crash the same container usually starts again, with its disk as it was, but do not count on that. Files that must stay belong in a [volume](volumes.md) or a [bucket](object-storage.md).

Every replica has a disk of its own. A file that one replica wrote is not there for the next request, which another may answer.

## Starting and stopping

Without a command of its own, a process runs what the image runs: its `ENTRYPOINT` and `CMD`. A command that you type runs in the image's shell instead, [without the entrypoint](processes.md#what-a-command-runs-in).

When a container has to go, it gets no new requests, and then `SIGTERM`, or the stop signal that the image names. It has 30 seconds to finish, or the time you [set](health-checks.md#time-to-stop), and is then killed.

If a container ends by itself, whatever its exit code, Havn starts it again after 5 seconds.

Several containers of the app can run at the same moment, also of two releases, because a deploy starts the new ones before it stops the old. Do not count on being alone.

What the app writes to its standard output and error is its [log](logs.md).

## The network

An app reaches the internet as any container does. It reaches a database only if the database is linked to it.

Apps have no private names for each other. One app calls another at its public address. That does not keep them apart: a container [can reach others on the same server](security.md#what-access-to-docker-means).

## Find the containers in Docker

On the server, `docker ps` shows containers with names such as `havn-shop-web-r14-0`: the app, the process, the release and a number. They carry labels to filter by:

```sh
docker ps --filter label=havn.app=shop
```

| Label | What is in it |
|---|---|
| `havn.app`, `havn.process`, `havn.release` | What the container belongs to |
| `havn.container` | Its name on Havn's pages |
| `havn.once` | On jobs, one-off commands and the release command, in place of `havn.process`: its name |
| `havn.database` | On databases: the name of the database |
| `havn.installation` | Which Havn made it, if several share one Docker |

Look, but do not stop or remove them by hand. Havn sees that a container is gone and starts another.
