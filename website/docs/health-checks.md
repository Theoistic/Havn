# Health checks

Havn asks every web container over HTTP whether it works, and sends visitors only to those that answer well. This page says what it asks, how to change that, and how to give containers more time to start and to stop.

## What Havn asks

Havn sends a `GET` request for one path straight to each container of the process `web`. Until you change it, the path is `/`.

- A status from 200 to 399 passes. A redirect passes and is not followed.
- Any other status, or no answer in time, fails.

The request goes to the lowest TCP port that the image exposes, or to 8080 if it exposes none. That port is also in the variable [`PORT`](app-environment.md). Your app must listen on all interfaces of the container, `0.0.0.0`. One that listens on `127.0.0.1` only cannot be reached.

If the image has a `HEALTHCHECK` of its own, a web container has to pass that as well.

Background [processes](processes.md) are not asked anything. They count as healthy while they stay up, and a `HEALTHCHECK` in the image does not matter for them.

## Change the check

Open the app's tab **Scaling and health** ([in the demo](demo:/apps/shop/runtime)). Under **Health checks and shutdown**, press **Change checks**, edit the fields and press **Save**. The command line has no command for this.

| Field | At first | Allowed |
|---|---|---|
| **Path to ask** | `/` | starts with `/`, up to 200 characters, no spaces |
| **Seconds between checks** | 10 | 2 to 300 |
| **Seconds to answer** | 3 | 1 to 60, and less than the time between checks |
| **Failed checks before a deploy fails** | 3 | 1 to 10 |
| **Seconds to finish requests when stopped** | 30 | 0 to 600 |

If your app answers `/` with 404 or asks for a login there, set another path **before the first deploy**. You can do that as soon as the app is created. A good path, such as `/healthz`, answers quickly and says whether this container can work. If it also fails when a database is slow, one slow database takes all your containers out at once.

New settings hold for containers started from then on, and for any that does not pass its check now. A container that passes keeps the check it was started with.

## During a deploy

The first check comes as soon as the container runs, then one after each interval. The new release gets visitors only when all of its containers are healthy and have stayed up for 5 seconds.

The [deploy](deploys.md) fails when:

- a new container fails as many checks in a row as you set;
- a new container ends by itself;
- the new containers are not all healthy within 2 minutes.

The release that was live goes on serving. The deploy says what was asked and what was answered, for example `GET / was answered with 404`.

### Give a slow app more time

With the settings above, checks come after 0, 10 and 20 seconds, so an app has about 20 seconds to give its first good answer. If yours needs longer to start, raise **Failed checks before a deploy fails**. With 10 failed checks, 10 seconds apart, it has about 90 seconds. More than 2 minutes is not possible: move the slow work to the [release command](release-command.md) or into a background process.

## After the deploy

One failed check is enough to take a container out: it gets no more requests until a check passes again. Havn keeps asking, and does not restart or replace it. Meanwhile the app is **Degraded** and its other containers get the requests.

If no container passes, visitors get an error page with status 503.

A container that ends by itself is another matter: Havn starts that one [again](apps.md#restart-a-process).

> [!NOTE]
> A container that hangs, but does not end, stays out until its check passes or somebody restarts it. With one replica, that means the app is down until then.

## Time to stop

When a container has to stop, because of a deploy, a restart or fewer replicas, the proxy sends it no new requests. It gets the stop signal, usually `SIGTERM`, and then **Seconds to finish requests when stopped** to end by itself. After that it is killed.

This time holds for every process of the app, for its [jobs and one-off commands](jobs.md) too. A worker that needs a minute to finish what it is doing needs a minute here. With 0, open requests are cut off.

If containers always take the whole time to stop, your program probably does not hear the signal. That happens when it runs behind a shell: see [what a command runs in](processes.md#what-a-command-runs-in).
