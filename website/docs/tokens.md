# Tokens and approvals

Give programs access that is limited, and decide on what they ask for. A token is what a CI system, a script or an AI agent signs in with. People use a passkey instead.

## Create a token

1. Open **Admin > Tokens** ([in the demo](demo:/admin/tokens)) and press **Create a token**.
2. Give it a name that says what uses it, such as `ci-shop`, in lower-case letters, digits and dashes. The audit log shows that name for all that is done with it.
3. Choose what it is **For**: **CI**, **Service** or **AI agent**.
4. Choose what it **May** do, and under **Expires after** how long it works: 30 days, 90 days, 1 year or never.
5. Press **Create token** and copy the secret.

![The list of tokens: what each is for, what it may do, when it ends and when it was last used.](../pictures/tokens.png)

The secret is shown only this once, because Havn does not keep it. If you lose it, revoke the token and make another.

**CI** and **Service** differ in name only. A token for an **AI agent** can do less: see [below](#know-what-no-token-can-do).

## Choose what it may do

| **May** | What that allows |
|---|---|
| **Read only** | See everything but the values of secrets, and change nothing |
| **Deploy to chosen apps** | See and deploy those apps, and nothing else |
| **Full** | Nearly everything a person can do. Most of what destroys something waits for a person |

A token that may deploy can start, cancel and repeat deploys of its apps, choose the image, branch and Dockerfile, read their logs, and push and fetch their code with Git. It cannot change which repository an app is built from, roll back, restart, scale or change variables. The code it deploys gets the variables of the app, secrets included.

Every token can read the logs of the apps it sees, so it can read a secret that an app printed. What a [one-off command](jobs.md#run-a-command-once) printed is shown only to people, and to a **CI** or **Service** token with **Full**. Any other token sees the output of the commands it ran itself. Of the rest it sees that there was one, and that the output is withheld.

> [!WARNING]
> Give **Full** only to what you would trust with your own sign-in. Without asking anybody, such a token can run commands in the containers of every app. So it can read what those apps know, their secret variables included, and change what they keep. An AI agent has to ask before it runs a command. It does not have to ask before it deploys, and an image it chooses gets the secrets of the app too.

## Use a token

The command line takes the address of your Havn and the token from the environment:

```sh
export HAVN_URL=https://havn.example.com
export HAVN_TOKEN=havn_ci_...
havn apps:list
```

- With the [HTTP API](http-api.md), send it in the header `Authorization: Bearer <token>`.
- With [`git push`](git-push.md), give it as the password.
- An [AI agent](ai-agents.md) sends it to `/mcp`.

## Decide on a request

What a token with full access asks for is done at once, unless it destroys something or loosens a rule. Then Havn does nothing yet and asks a person. An AI agent also has to ask before it runs a command, changes what an app runs, or gives an app data that is there already. [The list](#what-waits-for-a-person) is below.

Requests wait under **Admin > People**, on the card **Waiting for a person** ([in the demo](demo:/admin/people)), and [**Attention**](demo:/attention) says that there are some. Each shows who asks, for what and why. Open **Actions** beside it and choose **Approve** or **Deny**.

An approved request is carried out at once, in the name of the token. If it cannot be carried out at that moment, you are told why, and the request stays so that you can approve it later. If it never can be, because what it is about is gone for example, the request ends. A denied one changes nothing.

What can only fail does not become a request. Havn refuses it when the program asks, such as rebooting a server, which Havn cannot do.

A request waits until somebody decides. It lapses when its token is revoked or expires, or when the app it is about is deleted. A request to release variables also lapses when those variables change.

The program is told "Waiting for a person to approve it", with the number of the request. The command line then ends with an error, because nothing was done yet. Asking for the same again does not make a second request.

### Say why you ask

Whoever decides sees the reason, if the program gives one:

```sh
havn --reason "Nothing has used it for 40 days" apps:destroy legacy-export --yes
```

`HAVN_REASON` in the environment does the same, and so does the header `X-Havn-Reason` in the [HTTP API](http-api.md). Up to 500 characters are kept.

### What waits for a person

| About | What waits |
|---|---|
| Apps | Stopping or deleting one, rolling back, releasing variables. Removing a domain, your own certificate, a DNS credential, a process, a volume or a job. Stopping a run of a job or a one-off command |
| Databases | Deleting, upgrading or unlinking one, pointing an app at another one, changing the password, and a query that may change data |
| Backups | Restoring over live data, switching nightly backups or copies off, and removing the backup target |
| Buckets | Emptying, deleting or unlinking one, making it public or private, having its files deleted after some days, and changing or revoking a storage key |
| Servers | Emptying, cleaning up, giving up on or removing one, and changing when Havn cleans up |
| Havn itself | Updating it, changing its encryption key, removing a registry or an alert channel, switching a [rule](rules.md) off, and changing or removing a freeze window |
| Commands, from an AI agent | Running one, in a container that runs or in a fresh one. Adding or changing a job. Adding a process or changing its command. Changing the release command |
| Data, from an AI agent | Linking a database or a bucket to an app. Restoring a backup of a volume to a new volume |

The request of an agent shows the whole command. Read it to the end: it runs with the secrets of the app.

Restarting, scaling and showing the maintenance page do not wait. Nor does a deploy, unless a [rule](rules.md#have-a-second-admin-approve-each-deploy) asks for a second admin.

## Know what no token can do

Whatever its scope, a token made in the web UI cannot:

- invite or remove people, end sessions, or create and revoke tokens
- approve or deny a request, or a deploy that waits for a [second admin](rules.md#have-a-second-admin-approve-each-deploy)
- choose **Deploy anyway**, in a freeze window or after a scan
- set up the email server or an address that alerts go to
- let a new server in
- have a restored Havn [take over](restore-havn.md#have-it-take-over) from the old one
- give Havn the token of a Git repository, or make a deploy hook
- add a registry while [only listed registries](rules.md#allow-images-only-from-certain-registries) are allowed

A token for an AI agent also cannot ask for the value of a secret variable or a database password, make a storage key or change its secret, download a backup, or change where backups go.

All of this is refused, and the refusal is written to the [audit log](audit-log.md).

## Replace or revoke a token

A token cannot be extended. Create a new one, give it to the program, and revoke the old one.

The list shows when each token expires and when it was last used. It warns 7 days before a token expires, and points out one that nothing has used for 90 days.

**Revoke** stops a token at once and for good. Requests of it that still wait are dropped. A token goes on working after the person who made it is removed.

## Use the operator's token

`havn server` also has a token of its own, for whoever runs the server. The [installer](install.md) writes it to `/etc/havn/havn.env`, which only root can read. On the server you can use the command line with it:

```sh
sudo sh -c '. /etc/havn/havn.env; HAVN_TOKEN=$HAVN_BOOTSTRAP_TOKEN havn apps:list'
```

This token has no scope and never expires. What it asks for is done at once and never waits as a request, and it may do what other tokens may not, such as setting up email or approving a request. The audit log calls it `bootstrap`. It is not in the list of tokens, and it is refused for AI agents at `/mcp`.

To replace it, change `HAVN_BOOTSTRAP_TOKEN` in `/etc/havn/havn.env` and run `systemctl restart havn`. It needs at least 16 characters. If you start `havn server` yourself without that variable, it makes up a new token each time and prints it.
