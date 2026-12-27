# How code is built

What Havn takes from your repository, what a Dockerfile can use, and where the built image goes.

All of it is the same for code that you [push to Havn](git-push.md) and for code from [a repository elsewhere](git-repositories.md).

## What your repository needs

A Dockerfile. Havn does not guess how to build your code. What the finished image has to do, such as answering HTTP on the right port, is on [Deploy an image](images.md#what-the-image-has-to-do).

If the Dockerfile is at the top of the repository and is called `Dockerfile`, you have to set nothing. Otherwise press **Change** on the app's tab **Deploy** ([in the demo](demo:/apps/shop/deploy)), or give `havn deploy` the option:

| Field | Option | What it is | At first |
|---|---|---|---|
| **Build folder** | `--context` | The folder that is sent to the build, for a repository with several apps | The top of the repository |
| **Dockerfile** | `--dockerfile` | The path of the Dockerfile inside the build folder | `Dockerfile` |

For an app in the folder `web` with the Dockerfile `web/docker/Dockerfile`:

```sh
havn deploy shop --push --context web --dockerfile docker/Dockerfile
```

`COPY` can only reach files inside the build folder.

## What the build gets

The build gets the files of one commit, as Git has them. It does not get:

- **the Git history:** there is no `.git` folder, so `git describe` does not work in a build;
- **submodules:** their folders are empty;
- **files from Git LFS:** the build gets the small pointer files instead;
- **files that are not in Git.**

### Keep a file out of the image

> [!WARNING]
> `.dockerignore` is not applied. `COPY . .` copies every file that is in the commit, also those listed there.

Name the file in `.gitattributes` instead, and commit that:

```text
.env.production export-ignore
tests export-ignore
```

If you chose a build folder, this `.gitattributes` has to be in that folder.

## What a Dockerfile can use

On Linux servers, images are built with BuildKit, as with `docker build`. Several stages, `RUN --mount=type=cache` and heredocs work. On Windows servers there is no BuildKit.

You cannot pass build arguments or build secrets: an `ARG` always has its default value. The [variables](variables.md) of the app are not there during the build either, only when the container runs. If a build needs a password, for a private package registry for example, [build the image in CI](ci.md) and deploy that.

## Where it is built

Docker on one of your servers builds the image. Havn takes the server where the app would run, if that can build images, or else another one of the same kind, Linux or Windows. **How it is built** on the **Deploy** tab lists the servers that can.

A build may take 30 minutes, including fetching the code. It uses the processor and memory of that server, beside your running apps. If that is a problem, build in CI.

Havn itself fetches the code and then sends it to that server. So the other servers need neither `git` nor access to your repository, and a token for a private repository stays with Havn.

## Where the image goes

The built image stays in Docker on that server. It has a name such as `registry.havn.internal/shop:4f2c1a9…`, but it is in no registry, so you cannot pull it.

When another server needs the image, Havn copies it there. The log of the deploy says so.

[Cleaning up unused images](fleet.md#free-disk-space) on a server keeps the newest 5 images that Havn built for each app, or [as many as you say](fleet.md#how-many-builds-are-kept). Once an image is gone, also because its only server is gone, you cannot roll back to it. Deploy that code again to build it anew.

## When the build fails

The deploy fails, its log shows what the build said, and the release that was live goes on running. Some messages come from Havn:

- **No server here can build images:** none of your servers can build for the kind of system the app runs on. Deploy an image that was built elsewhere.
- **The commit has no folder of that name:** correct **Build folder**.
- **It took longer than 30 minutes:** use the cache in your Dockerfile, or build in CI.

Docker 26 cannot build for Havn if you switched on its containerd image store, which is an experiment in that version. Docker 29, which uses that store by default, can.
