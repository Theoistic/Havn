# Rules and freeze windows

Say what every deploy has to pass, and when nothing may be deployed. What you set here holds for every app and every admin.

## Switch a rule on or off

Open **Admin > Rules** ([in the demo](demo:/admin/rules)). The rules are on the card **Checked before every deploy**:

| Rule | While it is on |
|---|---|
| **No privileged containers** | No container gets rights over the server it runs on, or access to Docker. On from the start |
| **Images only from the registries listed here** | An image from anywhere else is refused |
| **Production deploys need a second admin** | A deploy waits until another admin approves it |
| **A secret in the image blocks the deploy** | See [image scanning](image-scanning.md) |
| **Critical image findings block the deploy** | See [image scanning](image-scanning.md) |

A rule holds as soon as you switch it on. Before one is switched off, Havn asks you to confirm. Both are written to the [audit log](audit-log.md) with your name. The command line cannot change rules.

**No privileged containers** is kept even when it is off, because Havn has no setting that gives a container more rights.

## Allow images only from certain registries

A registry is a server that images are pulled from, such as `ghcr.io` or Docker Hub.

1. On the card **Image registries**, press **Add a registry** for each one you want to allow. [Deploy an image](images.md) explains accounts and tokens.
2. Switch on **Images only from the registries listed here**.

A deploy of an image from elsewhere is refused before the image is pulled. Images that Havn builds from your code always pass. While the list is empty, only those can be deployed.

The rule also holds when you roll back, release variables, or change limits or processes. So add the registries of the apps you have before you switch it on. Nobody can let a single deploy past it.

- An address with a path, such as `ghcr.io/acme`, allows only what is below that path.
- An image without a registry in its name, such as `nginx`, is from Docker Hub: add `docker.io` for it.

## Have a second admin approve each deploy

Switch on **Production deploys need a second admin**. Havn does not know which of your apps are in production, so the rule holds for all of them.

A deploy then stops after the image is built and [scanned](image-scanning.md), before the [release command](release-command.md) and before anything of it starts. It says "Waiting for approval" on its own page, and is listed under [**Attention**](demo:/attention). Nobody is sent a message about it, so tell a colleague.

To decide, open the deploy and press **Approve** or **Deny**. Any admin can, except the one who started it. A [token](tokens.md) cannot, except the [operator's token](tokens.md#use-the-operators-token). A deploy that was denied changes nothing.

The rule is for new code, and also for releasing variables and changing the limits or processes of an app. It is not for rollbacks and restarts.

`havn deploy --wait` waits for the decision too, and fails if the answer is no.

> [!WARNING]
> With only one admin, there is nobody in the web UI who can approve that admin's deploys. [Invite a second person](people.md#invite-somebody) before you switch this rule on.

## Stop deploys for a while

A freeze window is a time in which nothing new is deployed, such as the weekend or the days around Christmas.

1. On the card **Deploy freeze windows**, press **Add a window**.
2. Give it a name, and choose whether it **Repeats** every week or applies once.
3. Say when it starts and when it ends. A weekly window starts and ends on the hour, and may run over the end of the week, such as from Friday 16:00 to Monday 07:00.
4. Press **Add window**.

The times are in the time zone of your Havn, not in the one you chose for yourself. The card names it, and [`time_zone`](settings.md#time-zone) sets it. Windows may overlap: deploys are frozen while any of them applies.

To change a window, open **Actions** beside it and choose **Edit**. To end it early or take it away, choose **Remove** there.

### What a window holds up

| What | During a window |
|---|---|
| A deploy by `git push`, command line, HTTP API, deploy hook or AI agent | Refused, with the time the window ends |
| A deploy that Havn starts when a branch changes | Waits for the end of the window |
| A deploy in the web UI | Refused, unless you choose **Deploy anyway** |
| Releasing variables, or changing limits or processes | Refused, also in the web UI |
| Rolling back, scaling, restarting | Goes ahead |
| A deploy that was started before the window | Goes ahead |

When the window ends, Havn deploys the newest commit of each [branch it watches](git-repositories.md#deploy-each-new-commit) by itself, if one arrived during the window. Until then the app's **Deploy** tab says that the commit waits, and until when. Code [pushed to Havn](git-push.md) is kept, but not deployed by itself: press **Deploy now** when the window has ended.

### Deploy during a window

On the app's **Deploy** tab, press **Deploy anyway** and confirm. The deploy is written to the audit log as `deploy_during_freeze` with your name. Only a person in the web UI can do this.

There is no such button for a release of variables, limits or processes. If one cannot wait, remove the window, release, and add the window again.

## Let a program change rules

A [token](tokens.md) that may do everything (**Full**) can switch a rule on and add a window at once. What loosens the rules [waits for a person](tokens.md#decide-on-a-request): switching a rule off, and changing or removing a window. While only listed registries are allowed, a token cannot add one to the list.
