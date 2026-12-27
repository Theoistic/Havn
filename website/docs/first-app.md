# Deploy your first app

Create an app, deploy an image, push your own code, and undo it again.

You need a Havn that you can sign in to, on [a server](install.md) or on [your own computer](try-havn.md#run-it-with-docker). You also need `git`, both where you write code and where Havn runs. Here the app is called `shop`, Havn is at `havn.example.com`, and its apps are under `apps.example.com`. Put your own names in their place.

The steps are for the web UI. Where a command does the same, it stands below them: do one or the other. The commands work [on the server](install.md#use-the-command-line-on-the-server), or on any computer with [a token](tokens.md) that has **Full** access. With such a token, releasing variables, going back and deleting wait until a person approves.

## Create the app

1. Open **Apps** and press **New app**.
2. Type `shop` as the **Name** and press **Create app**. The app's page opens, with a row of tabs.

```sh
havn apps:create shop
```

Nothing runs yet: an app is only a name until something is deployed to it.

## Deploy an image

Begin with an image that somebody else built, the web server nginx.

1. Go to the tab **Deploy**.
2. Under **Where the code comes from**, press **Change**.
3. Choose **Image**, type `nginx:alpine` and press **Save**.
4. Press **Deploy now**.

```sh
havn deploy shop --image nginx:alpine --wait
```

The page of the deploy opens and shows each step ([a finished one in the demo](demo:/apps/shop/deploys/38)). Havn pulls the image, starts a container, and waits until it answers. At the end the page says "v1 is live." That is the first release of your app.

## Open it

Go to the app's tab **Domains**. The first address in the list is the one Havn gave the app. Open it:

- On a server it is `https://shop.apps.example.com`. The certificate takes about a minute the first time. Until it is there, only `http://shop.apps.example.com` answers.
- On your own computer it is `http://shop.localhost:8080`, if you started Havn as [Try Havn](try-havn.md#run-it-with-docker) says.

You see "Welcome to nginx!".

## Set a variable

Apps get their settings as environment variables. Give this one a greeting, which your own page will show in a moment.

1. Go to the tab **Variables** and press **Add a variable**.
2. Type `GREETING` as the **Name** and `Hello from Havn` as the **Value**.
3. Press **Save as pending**. Nothing that runs has changed yet.
4. Press **Release 1 change**, and **Release 1 change** again in the question that follows.

```sh
havn variables:set shop GREETING="Hello from Havn"
havn variables:release shop --wait
```

This makes the release v2: the same image, with the new variable.

## Push your own code

An app that is built from code needs a [Dockerfile](builds.md). Make a new folder with two files. The first is `index.html`:

```text
<h1>${GREETING}</h1>
```

The second is `Dockerfile`:

```dockerfile
FROM nginx:alpine
# When it starts, nginx fills in the variables in each file that ends in .template.
ENV NGINX_ENVSUBST_OUTPUT_DIR=/usr/share/nginx/html
COPY index.html /etc/nginx/templates/index.html.template
```

In that folder, make a Git repository of them:

```sh
git init -b main
git add .
git commit -m "Say hello"
```

Git signs in to Havn with a token. Make one:

1. Go to **Admin > Tokens** and press **Create a token**.
2. Type `push-shop` as the **Name**. For **May**, choose **Deploy to chosen apps**, and then `shop`.
3. Press **Create token** and copy the secret. It is shown only this once.

Then tell the app to take what you push:

1. On the app's tab **Deploy**, press **Change**.
2. Choose **Push to Havn** and press **Save**.

The page now shows two commands with your own address in them. Run them in your folder:

```sh
git remote add havn https://shop@havn.example.com/git/shop.git
git push havn main
```

When Git asks for a password, paste the secret of the token.

Your terminal shows how Havn builds the image and deploys it as v3, and ends with the address of the app. Open it again: it says "Hello from Havn". From now on, every push of `main` is deployed. [Push code to Havn](git-push.md) has the details.

If Git says that the code is "Kept and not deployed", the source of the app is still the image. Choose **Push to Havn** as above, then press **Deploy now**.

## Go back

Suppose the new version is a mistake.

1. Go to the tab **Overview**.
2. Under **Releases**, press **Roll back** beside v2.
3. Press **Roll back to v2**.

```sh
havn rollback shop v2
```

After some seconds the nginx page is back. A rollback is a deploy as well: it makes a new release, v4, with the image and the variables of v2. Your own version is still there as v3, and you can go to it in the same way. [Roll back](deploys.md#roll-back) says what a rollback does not bring back.

## Delete the app

1. Go to the tab **Scaling and health**.
2. Under **Delete this app**, press **Delete shop**.
3. Type the name of the app and press **Delete shop for good**.

```sh
havn apps:destroy shop --yes
```

> [!WARNING]
> This cannot be undone. The containers, all releases, the variables, the addresses and the code you pushed to Havn are gone. The files in your own folder stay.

The token `push-shop` is of no more use. Remove it with **Revoke** under **Admin > Tokens**.

## If something does not work

- **The deploy failed.** Its page says in which step, and why. What was live before goes on running.
- **The address does not open.** The tab **Domains** says what is missing: the DNS record, or the certificate.
- **Havn cannot build.** The tab **Deploy** says so if `git` is missing on the server. Install it and restart Havn.

[When something does not work](troubleshooting.md) goes further.

## Where to go next

- Serve the app at [your own domain](domains.md).
- Give it [a database](databases.md).
- Tell Havn [what a healthy app answers](health-checks.md), if yours does not answer at `/`.
- Read what [an app finds in its container](app-environment.md) before you bring your own.
