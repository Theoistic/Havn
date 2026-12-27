# Scan images for secrets and known holes

Stop a deploy whose image has a private key in it, or a critical security hole that a newer version fixes. Scanning is off until you switch it on.

## Switch scanning on

1. Open **Admin > Rules** ([in the demo](demo:/admin/rules)).
2. On the card **Checked before every deploy**, switch on one of these rules, or both:

| Rule | What stops a deploy |
|---|---|
| **A secret in the image blocks the deploy** | A private key in the image, or a key or token of a well-known service |
| **Critical image findings block the deploy** | A package in the image with a known critical hole (a vulnerability) that a newer version fixes |

A rule holds for every app. While either is on, each new image is scanned for both. Only what you switched on stops a deploy. Everything else that is found is listed. The command line cannot switch rules.

> [!NOTE]
> The first scan also fetches the scanner and its list of known holes. That takes a minute or more, and about 1.8 GB on the disk of the server that scans. Later scans take seconds.

## See what was found

On the app's tab **Deploy**, open the deploy from the list **Deploys so far** ([one in the demo](demo:/apps/shop/deploys/38)). The card **Scan of the image** lists every finding, the worst first: how severe it is, what and where it is, and the version that fixes it. For a secret it names the file and the kind of key, never the key itself.

With the command line:

```sh
havn release:scan shop       # the newest release
havn release:scan shop v3
```

Holes are critical, high, medium or low, or not rated. The worst 100 findings are listed and the others counted. Havn keeps the list for the live release and for the newest 20 deploys of each app.

The image is scanned before anything of it runs, also before the [release command](release-command.md). If a [second admin](rules.md#have-a-second-admin-approve-each-deploy) has to approve the deploy, they see the findings first.

## When a scan stops a deploy

Nothing of the new image has run, and the live release goes on.

**For a secret**, build the image without it, and replace the key: whoever has the image can read it. A later line in the Dockerfile that deletes the file is not enough, because the file stays in the layer before. Havn looks in every layer.

**For a hole**, build the image with the version under **Fixed in**. Often that means a newer base image.

Then deploy again.

### Deploy it all the same

Press **Deploy anyway** on the page of the stopped deploy. That starts a new deploy of exactly the image that was scanned, without building it again.

- Only a person in the web UI can do this. A token cannot, so neither can the command line or an AI agent.
- It is written to the [audit log](audit-log.md) as `deploy_despite_scan`, with your name.
- It goes ahead during a [freeze window](rules.md#stop-deploys-for-a-while).
- It still waits for a second admin if that rule is on.

### When the image could not be scanned

An image that could not be scanned is stopped as well, and the deploy says why. A common reason is that the server cannot reach the internet, where the list of known holes comes from. Press **Run again** once that is solved, or **Deploy anyway**.

Images of Windows apps cannot be scanned. With one of the rules on, each deploy of a Windows app needs **Deploy anyway**.

## Know what is not found

- **Ordinary passwords.** `DB_PASSWORD=...` in a file of the image passes. Only keys and tokens that can be known by their form are found.
- **Variables in the Dockerfile.** What an image sets for itself with `ENV` is not looked at.
- **Files that are not in the image.** What is only in the repository is not looked at.
- **Holes in a system that gets no security updates any more**, or that the scanner does not know. Such an image passes, and the deploy says that holes may be missing.
- **Holes that become known later.** An image is scanned when it is deployed. What runs is not scanned again until the next deploy.

A critical hole without a fix does not stop a deploy, because you could do nothing about it. It is listed.

## Know which deploys are not scanned

- A rollback, because it has to be quick and the image ran before.
- A deploy that only changes settings, and a restart: both run the image that is live.
- An image that was scanned in the last 24 hours, also for another app. The earlier findings are used.

The deploy says so in each case.

## Know what a scan needs

- **Internet**, on the server that scans. An image that Havn built is scanned on the server that built it, any other where the app would run.
- **Disk.** The scanner's list is kept in the Docker volume `havn-scanner`. The first image with Java in it fetches a second list, and then the volume is about 3.4 GB. The image also needs room while it is looked at.
- **Memory and CPU.** At most 2 GiB and one core.
- **Time.** One image is scanned at a time. Another deploy waits, and says so. A scan that takes longer than 30 minutes is given up, and the deploy is stopped.

The scanner is [Trivy](https://trivy.dev). Havn runs one fixed version of it, in a container that is removed after each scan. The scanner is given the image as a file and has no access to Docker itself.
