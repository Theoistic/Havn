# Processes, replicas and limits

One app can run several programs from the same image, such as a web server and a background worker. Each of them is a process, with its own command, its own number of copies and its own limits for CPU and memory.

Every app has the process `web`. It gets the requests of visitors and must answer HTTP. It cannot be removed. An app that has nothing to show still needs a small HTTP endpoint in `web`, because a deploy only succeeds once [its health check](health-checks.md) is answered.

Every other process does background work. It gets no port and no requests, and counts as healthy while it stays up.

Havn keeps the list of processes itself. It does not read a `Procfile` or anything else from your code.

## Run more or fewer replicas

A replica is one running copy of a process. On the app's tab **Overview**, press **+** or **−** beside the process. Or:

```sh
havn ps:scale shop web=3
```

This takes effect at once and needs no deploy. When you scale down, a replica that stops gets time to [finish its requests](health-checks.md).

Havn refuses it when:

- the number is outside the process's own bounds, which are 1 to 6 until you [change them](#set-the-bounds-and-limits);
- no server has room for even one more replica. If only some fit, those start, and the app's page says what the others lack;
- a deploy of the app runs, or the app is stopped.

The number does not follow the load by itself. The [advisor](advisor.md) suggests changes, and a person applies them.

## Add a background process

Open the app's tab **Scaling and health** ([in the demo](demo:/apps/shop/runtime)). Under **Processes**, press **Add a process**, fill in **Name** and **Runs**, and press **Add**. Or:

```sh
havn ps:add shop worker "bin/worker"
havn ps:list shop
```

The name follows the same rules as [the name of an app](apps.md#create-an-app). The command has at most 500 characters: put anything longer in a script in the image.

If the app runs, the change goes live as a [deploy](deploys.md) of the image that is live. Nothing is built, and the [release command](release-command.md) does not run. If the app does not run, the change is saved for its next start.

## Change what a process runs

On **Scaling and health**, under **Processes**, press **Actions** beside the process, then **Change command**. Edit it and press **Save**. Or:

```sh
havn ps:command shop web "bin/server --port 8080"
havn ps:command shop web ""    # back to the image's own command
```

This goes live as a deploy too.

### What a command runs in

Commands you type run in the shell of the image, `/bin/sh -c`, or `cmd /S /C` in a Windows image. The same holds for [jobs, one-off commands](jobs.md) and the [release command](release-command.md).

- **The image's entrypoint does not run.** If your command needs what the entrypoint sets up, call it yourself: `/entrypoint.sh bin/worker`.
- **An image without a shell** can only run its own command. Leave the command empty.
- **If the line runs more than one program,** start the last one with `exec`, as in `bin/prepare && exec bin/worker`. Otherwise the shell gets the signal to stop, and your program is killed without having heard it.
- **Keep passwords out of it.** The text is shown on pages, in the terminal and in logs. Put the password in a [secret](variables.md) and use the variable in the command.

## Remove a process

On **Scaling and health**, under **Processes**, press **Actions** beside the process, then **Remove**, and confirm with **Remove the process**. Or:

```sh
havn ps:remove shop worker --yes
```

Its containers stop once the deploy that takes it out is live. A process with a [volume](volumes.md) cannot be removed: delete the volume first.

## Set the bounds and limits

On **Scaling and health**, under **Replicas and limits**, press **Change** beside the process. This is only in the web UI and the [HTTP API](http-api.md), not in the command line.

| Field | Allowed | At first |
|---|---|---|
| **Fewest replicas** | 1 or more | 1 |
| **Most replicas** | up to 50 | 6 |
| **CPU for each replica, in cores** | 0.05 up to the cores of your largest server | 0.5 |
| **Memory for each replica, in MiB** | 32 up to the memory of your largest server | 512 |

New bounds apply at once, and hold for everybody. If the process has more or fewer replicas than they allow, Havn moves the number into them. To run nothing at all, [stop the app](apps.md#stop-and-start-an-app).

New limits for CPU and memory go live as a deploy, with new replicas started beside the old ones, unless the app [stops the old containers first](deploys.md#stop-the-old-containers-first).

A process that wants more CPU than its limit gets slower. One that wants more memory is killed and started again, and its logs say that it ran out of memory (exit 137). Memory you promise to a process is [taken from what a server has to give](apps.md#where-the-containers-run), used or not.

## When a change does not go live

- **While a deploy of the app runs,** you cannot add, change or remove a process, or change its CPU and memory. Wait until it has ended.
- **During a [freeze window](rules.md#stop-deploys-for-a-while)** these changes are refused, and **Deploy anyway** is not offered for them.
- **If no server has room** for the new containers beside the ones that run, the change is refused or its deploy fails. Both say what is missing.
- **If the deploy fails, is cancelled or is not approved,** Havn takes the change back, and what ran goes on. The page says why. Such a deploy cannot be run again from its own page: make the change once more.

A [rollback](deploys.md#roll-back) brings back the image and the variables of an earlier release. Processes, commands, limits and volumes stay as they are today.
