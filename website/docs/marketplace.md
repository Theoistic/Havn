# Install from the marketplace

Install a program that many people run, such as WordPress, Nextcloud or Grafana. Havn makes the app together with its database, its volumes and its passwords, and starts it.

## Install a program

1. Open **Apps** and press **Marketplace**. The buttons with the same name on **Databases** and **Object storage** lead there too.
2. Pick a kind of program at the top, or type into **Search**, and press **Install** on the one you want.
3. Type a **Name**, or keep the one that is offered. It becomes part of the address and cannot be changed later. If you have several servers, pick the **Server** that is to hold the data.
4. **What it gets** lists the image, the database, the volumes, the memory and the disk. Press the button to install.

![The marketplace: cards of programs to install, under a row of kinds and a search field.](../pictures/marketplace.png)

The app's page opens and shows the first deploy. If the program needs a database, the deploy waits until that is ready. Downloading the image can take some minutes.

Then read the card **from the marketplace** on the app's page. It says what to do first, such as where the password is, and has the address of the program's manual.

> [!WARNING]
> Some programs give the first person who opens them the account of the administrator. The card says which. Open those at once, before somebody else does.

In the terminal:

```sh
havn market:list                              # what there is
havn market:install wordpress blog --wait     # as the app blog
```

## What there is

| For | Programs | Database it gets |
|---|---|---|
| Websites and content | WordPress, Ghost | MySQL |
| Websites and content | Directus | PostgreSQL |
| Files and storage | Nextcloud | PostgreSQL |
| Files and storage | File Browser | None |
| Databases and search | Meilisearch, Qdrant | None |
| Monitoring and analytics | Umami | PostgreSQL |
| Monitoring and analytics | Uptime Kuma, Grafana | None |
| Tools | NocoDB, Miniflux | PostgreSQL |
| Tools | n8n, Gitea, Vaultwarden | None |

The marketplace also leads to what Havn runs itself: [PostgreSQL, MySQL and Redis](databases.md) and [buckets](object-storage.md).

n8n and Vaultwarden work only at an address that begins with `https://`. Their page warns you if the [default address](domains.md) of an app has no certificate on your server.

File Browser, Gitea, Meilisearch and Qdrant cannot run twice at the same time, because they lock their files. Havn therefore sets these apps to [stop the old containers first](deploys.md#stop-the-old-containers-first). Visitors get an error for a moment at every deploy, also when you release changed variables.

Every start of Vaultwarden takes about a minute, because its image [checks itself](health-checks.md) only once a minute. A deploy leaves the old one running meanwhile, a restart does not.

Any other image runs too: [create an app](apps.md#create-an-app) and [deploy the image](images.md) to it.

## What you get

An installed program is an app like any other. You can change its [variables](variables.md), [limits](processes.md), [domains](domains.md) and [volumes](volumes.md), look at its [logs](logs.md), and stop or delete it.

- **Database.** It is called like the app with `-db` at the end, such as `blog-db`, and is [backed up every night](database-backups.md). An app that gets one has a name of at most 27 letters, so that there is room for the ending.
- **Volumes.** They keep the files of the program. [Backups of volumes](volume-backups.md) are off until you turn them on.
- **Passwords and keys.** Havn makes new ones for every installation. They are secrets under **Variables**.
- **Parts of the database's address.** Many programs want the host, the user and the password each in a variable of its own. Havn sets these and [changes them by itself](variables.md#variables-that-havn-sets) when the password of the database changes.

The programs are made by others, each under its own license. Havn has nothing to do with their makers and does not check what is in their images. [Image scanning](image-scanning.md) works for them too, and so does [the rule about registries](rules.md): an image from a registry that is not allowed is not installed.

## Give it a domain of your own

Some programs have to know their own address. Havn writes the default address into a variable when it installs them, and does not change it afterwards. After you have [added a domain](domains.md), set that variable to the new address and release it:

| Program | Variable |
|---|---|
| Ghost | `url` |
| Directus | `PUBLIC_URL` |
| Nextcloud | `NEXTCLOUD_TRUSTED_DOMAINS`, without `https://` |
| Grafana | `GF_SERVER_ROOT_URL` |
| n8n | `N8N_EDITOR_BASE_URL` and `WEBHOOK_URL` |
| NocoDB | `NC_PUBLIC_URL` |
| Gitea | `GITEA__server__ROOT_URL` |
| Miniflux | `BASE_URL` |
| Vaultwarden | `DOMAIN` |

WordPress keeps its address in its own settings, under **Settings**, **General**. Change it there, before you take the old address away.

## Update a program

Havn installs one exact version and does not update it by itself. On the app's tab **Deploy**, change the image to a newer tag and deploy it. Read the program's notes about the new version first, and make a backup of its database and its volumes: many programs change their data at the first start and cannot go back.

## Delete a program

[Delete the app](apps.md). Its database stays, with its data and its backups, until you [delete that](databases.md) too.
