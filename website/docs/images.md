# Deploy an image

Run a container image from a public or a private registry.

## Deploy it

1. Open the app and go to the tab **Deploy** ([in the demo](demo:/apps/intranet/deploy)).
2. Press **Change**, choose **Image** and type its name, such as `ghcr.io/acme/shop:1.4.2`.
3. Press **Save**, then **Deploy now**.

Or, for an app that exists already:

```sh
havn deploy shop --image ghcr.io/acme/shop:1.4.2 --wait
```

The command also saves the image as the source of the app, so that **Deploy now** uses it from then on.

The image has to be in a registry. Havn pulls it for every deploy, and does not use an image that exists only in the Docker of the server.

Write the name in lower case, without `https://`. A name without a registry, such as `nginx:1.27`, is taken from Docker Hub.

## What the image has to do

- **Answer HTTP.** The process `web` must answer the path `/` with a status from 200 to 399, or another path that you [set](health-checks.md). Otherwise the deploy fails and says what was answered.
- **Listen on the right port.** That is the lowest TCP port the image exposes, or 8080 if it exposes none. Your app finds the number in the variable [`PORT`](app-environment.md).
- **Listen on all interfaces,** `0.0.0.0`, not only on `localhost`.

What else a container finds when it starts is on [What an app finds in its container](app-environment.md).

## Tags that move

At each deploy, Havn looks up which image the tag stands for and notes its digest. The release runs exactly that image, on every server and after a rollback, even if somebody pushes another image with the same tag.

To get the new contents of a tag, deploy again. Havn does not watch registries: a push to one deploys nothing by itself. Your CI can [start the deploy](ci.md).

A tag for each version or commit makes it clear what runs. The web UI warns you about `latest` and about names without a tag, because two deploys of them can run different code.

> [!NOTE]
> Keep old images in the registry for as long as you may want to roll back to them. A server that does not have the image any more has to pull it again, by its digest.

## Use a private registry

Open **Admin > Rules** ([in the demo](demo:/admin/rules)). Under **Image registries**, press **Add a registry** and fill in:

| Field | What to type |
|---|---|
| **Address** | The host, and a path if the account is only for a part of it: `ghcr.io` or `ghcr.io/acme` |
| **User** | The user name of the account |
| **Token** | A token or password that may read images |
| **Token ends** | The day the token expires, if it does. The list then warns you from 14 days before. Havn sends no message about it. |

Press **Add registry**. Havn signs in to the registry to check the account. It keeps the token encrypted and never shows it again. If two entries fit an image, the one with the longer address is used. The command line has no command for registries.

From a registry that is not listed, or listed without a user and token, Havn pulls as anybody may. Public registries often limit how many images you can pull that way.

### Change or remove the account

Both buttons are under **Actions** beside the registry.

**Rotate** replaces the token. The old one is forgotten at once.

**Remove** forgets the registry. Containers that run go on running, but Havn can no longer pull private images from there: deploys, rollbacks and new replicas on another server fail until you add it again.

## Allow only certain registries

The rule **Images only from the registries listed here**, on the same page, refuses images from anywhere else before anything is pulled. It holds for rollbacks and for changed variables, limits and processes too. Images that Havn builds from your code are not affected. [Rules](rules.md#allow-images-only-from-certain-registries) says how to switch it on.

## When the image cannot be pulled

The deploy fails, and what was live goes on running. The usual causes:

- The name or the tag is wrong.
- The image is private and its registry is not listed, or the token has expired. The table under **Image registries** shows the state of each account.
- The server that should run it cannot reach the registry. Each server pulls for itself.
- The image is for another kind of processor or system than the server.
- Pulling and starting took longer than 10 minutes.
