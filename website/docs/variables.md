# Variables and secrets

Give an app its settings and passwords as environment variables: add them, keep them secret, bring over a file of them, and release changes to what runs.

Variables are set on the app's tab **Variables** in the web UI ([in the demo](demo:/apps/shop/variables)), or [with commands](#with-the-command-line). A program can use the [HTTP API](http-api.md).

## Add or change a variable

1. Press **Add a variable**. For one that is there already, press **Actions** beside it, then **Edit**.
2. Fill in **Name** and **Value**. Tick **Keep it secret** for a password, a key or a token.
3. Press **Save as pending**. Nothing that runs has changed yet.
4. Repeat for as many as you like, then press **Release 1 change** (or however many there are) and confirm.

![The variables of an app: one that Havn sets, two that are readable, and a secret that is hidden.](../pictures/variables.png)

Releasing starts a [deploy](deploys.md) of the image that is live now, with the new values. Nothing is built and the [release command](release-command.md) does not run. New containers start beside the old ones, and visitors move over once the new ones are healthy, unless the app [stops the old containers first](deploys.md#stop-the-old-containers-first).

If the app is stopped or was never deployed, the values are stored and used when it next starts.

A name has up to 64 letters, digits and underscores, and does not start with a digit. A value has up to 32 KiB and is kept exactly as you type it, spaces included. It may be empty, unless it is a secret.

The form takes a single line. For a value with line breaks, such as a private key in a PEM file, use [Import from .env](#bring-over-a-env-file) or [a file](#with-the-command-line).

To remove a variable, press **Actions** beside it, then **Remove**. That is a pending change too.

### With the command line

```sh
havn variables:list shop
havn variables:set shop GREETING="Hello" LOG_LEVEL=debug
havn variables:remove shop LOG_LEVEL
havn variables:release shop --wait
```

Setting and removing save pending changes, as in the web UI. Nothing that runs changes until you release them, and that releases what other people saved too. The command lists what it releases.

A secret cannot be typed into a command, because other users of a computer can read those and your shell remembers them. Give the name alone. The value then comes from a file, or from what you pipe into the command:

```sh
havn variables:set shop STRIPE_SECRET_KEY --file stripe-key.txt
```

Add `--secret` if the name does not show that it is one. What is a secret already stays one. To make it readable again, to see its value or to take back a pending change, use the web UI.

## Pending changes

**Pending changes** lists what was saved and not released, with who saved it. The list belongs to the app, not to you: everybody sees it, and whoever releases it releases all of it. **Take back** drops a single change.

If somebody saves or takes back something while you look at the list, your release is refused, so that you never release what you have not seen. The page then shows what is new. Release both, or take yours back.

A release is also refused while a deploy of the app runs and during a [freeze window](rules.md#stop-deploys-for-a-while), where **Deploy anyway** is not offered. The changes stay pending. They also stay pending when somebody deploys new code: that release gets the variables that are live.

If the deploy fails, is cancelled or is not approved, the old values stay in use and the changes are pending again. That deploy cannot be run again from its own page: correct what was wrong and release once more.

## Bring over a `.env` file

Press **Import from .env** and paste the text, up to 64 KiB at a time. Before anything is saved, a table shows what each line would do. Then press **Save 4 as pending**, with your own number in it.

```text
# Lines that start with # are skipped, and so are empty ones.
NODE_ENV=production
export CURRENCY=DKK
GREETING="Welcome to the shop"
STRIPE_SECRET_KEY=sk_test_example
SIGNING_KEY="-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIExample
-----END PRIVATE KEY-----"
```

- `export` in front, quotes around the value and a comment behind it are dropped. In a value without quotes, a comment begins with a space and `#`.
- If a name comes twice, the last one counts.
- A new name with SECRET, TOKEN, PASSWORD, PASSWD, KEY, DSN or CREDENTIAL in it is kept secret without asking.
- A value in quotes may go on over several lines, and keeps its line breaks. If the quotes are never closed, nothing after that line is read, and the table says so.
- Between double quotes, `\n` is a line break, so a key that was written on one line gets its lines back. `\"` is a quote and `\\` a backslash. Without quotes or between single ones, `\n` stays two characters.
- `$OTHER` is not replaced.
- A line that cannot be read is left out, and the table says why.

## Secrets

A secret is stored encrypted, and its value is hidden on the page. To see it, press **Actions** beside it, then **Show**. Only you see it, for 30 seconds, and the [audit log](audit-log.md) notes that you looked. An [AI agent](ai-agents.md) cannot do that. But if its [token](tokens.md) may deploy the app, the image it chooses gets the secrets.

In the container a secret is an ordinary environment variable. Havn does not search what your app and its jobs print: if they write a secret to their output, the secret is in the [logs](logs.md).

Havn does search the log of a deploy, which has what the build and the [release command](release-command.md) print, and the output of a [one-off command](jobs.md#run-a-command-once). There it writes `[hidden]` in the place of each value of the app's secrets, those of linked databases and buckets included. It finds a value only as it is, and not one that was encoded, such as in Base64. It also leaves a value alone that is shorter than 6 characters.

Secrets are locked with Havn's own key, the file `havn.key` on its server. Without that file they cannot be read again, not from a backup either. [Keep a copy of the key](backup-havn.md#store-a-copy-of-the-encryption-key) somewhere else.

## Variables and releases

A container always runs with the variables of its release. A restart, another replica or a move to another server never brings in a change that was not released.

A [rollback](deploys.md#roll-back) brings back the variables of the release you go back to, also secrets that were removed since. The variables that Havn sets for databases and buckets stay as they are today.

## Variables that Havn sets

Some variables come from Havn. You cannot set or change them, and no name of yours may be `PORT` or begin with `HAVN_`.

| Variable | Where it comes from |
|---|---|
| `PORT` | The port on which `web` has to answer. |
| `HAVN_APP`, `HAVN_PROCESS`, `HAVN_RELEASE` | Which app, process and release the container belongs to. |
| `DATABASE_URL`, `REDIS_URL` | A [database](databases.md) that is linked to the app. |
| Others, such as `WORDPRESS_DB_HOST` | The same database, for a program from [the marketplace](marketplace.md) that wants the parts of the address one by one. |
| `S3_*` and `AWS_*` | A [bucket](object-storage.md) that is linked to the app. |

[What an app finds in its container](app-environment.md) has all of them, with examples.

When a linked database gets a new password, or a bucket a new key, Havn restarts the app with the new value by itself. That does not wait for a freeze window to end or for anybody's approval. What to do when such a restart fails is on [Databases](databases.md#if-an-app-was-not-restarted).
