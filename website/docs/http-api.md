# The HTTP API

Read the state of Havn and send it commands from a program of yours, with a token and JSON.

For most scripts the [command line](cli.md) is less work: it waits for deploys, explains errors and ends with a code your script can check. Use the API when you cannot run `havn`, or need something it does not have.

> [!WARNING]
> This is the API of Havn's own web UI. It can do everything the web UI can, and it changes together with it. A command that works today can look different in the next version, so try your program again after every [update](updates.md). `/api/health`, the [deploy hook](ci.md) and [the address for AI agents](ai-agents.md) are made for other programs.

## Send a command

Make a [token](tokens.md) under **Admin > Tokens**, and send it with every request in the header `Authorization`. This restarts a process of an app:

```sh
export HAVN_TOKEN='the secret of the token'
curl https://havn.example.com/api/ui/v1/commands \
  -H "Authorization: Bearer $HAVN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"id":1,"command":{"Apps":{"Restart":{"app":"shop","process":"web"}}}}'
```

The answer has the same `id`, and an `outcome` that is either `Ok` or `Err`:

```json
{"id":1,"outcome":{"Ok":{"note":"Restarting web."}}}
```

```json
{"id":1,"outcome":{"Err":{"why":"Missing","message":"There is no app called nope. It may have been deleted."}}}
```

> [!NOTE]
> Both come with the HTTP status 200. To know whether something was done, look at `outcome`.

### What a command looks like

A command names an area, then what to do, then its details.

| To | Command |
|---|---|
| Create an app | `{"Apps":{"Create":{"name":"shop"}}}` |
| [Install a program](marketplace.md) | `{"Apps":{"Install":{"item":"wordpress","name":"blog"}}}` |
| Deploy an image | `{"Deploys":{"Start":{"app":"shop","source":"image ghcr.io/acme/shop:1.4.2"}}}` |
| Change the replicas | `{"Apps":{"Scale":{"app":"shop","process":"web","replicas":2}}}` |
| Save a variable | `{"Config":{"Stage":{"app":"shop","changes":[{"Set":{"name":"MODE","value":"live","secret":false}}]}}}` |
| Show the maintenance page | `{"Apps":{"Maintenance":{"app":"shop","on":true}}}` |
| Back up a database | `{"Databases":{"Backup":{"name":"shop-db"}}}` |
| Acknowledge an alert | `{"Alerts":{"Acknowledge":{"id":7}}}` |

There is one for every button in the web UI. To find it, open the developer tools of your browser, go to the network tab, press the button, and look at what was sent to `/api/ui/v1/commands`. The areas are `Session`, `Apps`, `Deploys`, `Config`, `Work`, `Nodes`, `Advice`, `Alerts`, `Databases`, `Volumes`, `Storage`, `Admin` and `System`.

`id` is a number of your choice. Havn only sends it back: a command that you send twice is carried out twice, also with the same `id`.

### What is in the answer

When it worked, `Ok` has:

| Field | What it says |
|---|---|
| `note` | What was done, in a sentence, or `null` |
| `deploy` | The number of the deploy that was started |
| `held` | The number of a request. **Nothing was done yet**: a person has to approve it |
| `value` | A secret that is shown only now, such as a new token |
| `file` | Where a file waits: `address` and `name` |

Only `note` is always there. `Err` has a `message` for people, and `why`:

| `why` | What it means |
|---|---|
| `Invalid` | Something in the command cannot be, such as a name with a space |
| `Missing` | What it is about does not exist |
| `Conflict` | It does not fit the state right now, such as a name that is taken |
| `NoRoom` | No server has enough memory, CPU or disk |
| `Refused` | A rule or the scope of the token does not allow it |
| `Failed` | Havn tried, and it did not work |

### Commands that wait for a person

Most of what deletes or stops something waits for approval when a token sends it, and so does a command that an AI agent wants to run. Say why in the header `X-Havn-Reason`: the person who decides reads it.

```json
{"id":9,"outcome":{"Ok":{"note":"Waiting for a person to approve it, as request 1. Nothing was done yet.","held":1}}}
```

Only the [operator's token](tokens.md#use-the-operators-token) never waits. [Tokens and approvals](tokens.md#what-waits-for-a-person) says what waits and what no token may do.

## Read the state

```sh
curl https://havn.example.com/api/ui/v1/snapshot \
  -H "Authorization: Bearer $HAVN_TOKEN"
```

The answer is everything the token may see, in one piece:

```json
{"cursor":143,"snapshot":{"now":1798047248709,"apps":[],"deploys":[]}}
```

It is shortened here. In `snapshot` are, among others:

| Key | What is in it |
|---|---|
| `apps` | Apps, their processes and releases |
| `deploys` | Deploys with their steps and log |
| `cluster` | Servers (`nodes`) and `containers` with their load |
| `config` | Variables, domains, health checks and volumes of each app |
| `work` | Log lines, jobs and one-off commands. `withheld` is `true` where a command printed something that this token [may not see](tokens.md#choose-what-it-may-do) |
| `alerts`, `advice`, `analytics` | What those pages show |
| `databases`, `volumes`, `storage` | Databases, backups of volumes, buckets |
| `admin`, `audit`, `system` | Tokens and people, the audit log, Havn itself |

Times are milliseconds since 1970, and sizes are bytes unless the name says otherwise. The value of a secret is in it only for a short while after a command asked for it.

> [!NOTE]
> With a wrong, expired or revoked token you get the status 401, as with a command. Without any token you get the state a stranger sees: the lists are empty, and so is `snapshot.session.name`.

### Wait for a change

To see a change as soon as it is there, ask with the `cursor` you have:

```sh
curl "https://havn.example.com/api/ui/v1/events?after=143" \
  -H "Authorization: Bearer $HAVN_TOKEN"
```

Havn answers with the whole state and a new cursor once something has changed, or after 25 seconds with the same cursor. Then ask again with the cursor you got. Let your program wait for 40 seconds before it gives up. While containers run, their load changes the state about once a second, so pause between two requests if you do not need every one.

### Follow a deploy

Take the number from `deploy` in the answer, and look for it in `snapshot.deploys` until its `state` says how it ended:

| `state` | What it means |
|---|---|
| `"Queued"`, `"Running"` | It waits for another deploy of the app, or is under way |
| `"WaitingForApproval"` | A second admin has to approve it |
| `"Succeeded"` | The new release is live |
| `{"Failed":{"reason":"..."}}` | It failed, and the release before it goes on serving |
| `{"Cancelled":{"by":"..."}}` | A person or a token stopped it |
| `{"Denied":{"by":"..."}}` | A second admin said no |

`havn deploy shop --image ghcr.io/acme/shop:1.4.2 --wait` does the same in one line.

## Fetch a file

A command that makes a file, such as an export of the audit log or the download of a backup, answers with an address:

```json
{"id":11,"outcome":{"Ok":{"note":"Exported 3 entries as havn-audit-2026-12-23.csv.","file":{"address":"/api/ui/v1/files/3a37f5ac...","name":"havn-audit-2026-12-23.csv"}}}}
```

`GET` it with the same token. It works once, for two minutes.

## All addresses

| Address | Sign-in | What it is for |
|---|---|---|
| `GET /api/health` | none | Answers `{"version":"0.1.0"}` while Havn runs. For monitoring |
| `GET /api/ui/v1/snapshot` | token | The state |
| `GET /api/ui/v1/events?after=<cursor>` | token | The state, once it has changed |
| `POST /api/ui/v1/commands` | token | A command |
| `GET /api/ui/v1/files/<secret>` | token | A file that a command made |
| `POST /api/hooks/deploy/<secret>` | the secret | Deploys an app: [Deploy from CI](ci.md) |
| `POST /mcp` | token | [AI agents](ai-agents.md) |
| `/git/<app>.git` | token | [`git push`](git-push.md) |

The other addresses below `/api/ui/v1`, for passkeys and for servers that join, are not for programs of yours: they belong to the browser and to Havn itself.

## Headers

| Header | What it is for |
|---|---|
| `Authorization: Bearer <token>` | Says who you are. It counts before a browser's cookie |
| `Content-Type: application/json` | Needed with every command |
| `X-Havn-Reason` | Why a token asks for something that waits for a person |
| `Accept-Encoding: gzip` | Has the state sent compressed |

The [audit log](audit-log.md) names the token, and says that a command came through the API, or from an agent if the token is for one.

## Errors and limits

When the request itself is at fault, the status is not 200, and the answer looks like this:

```json
{"code":"unauthorized","message":"Sign in first: this needs a session or a valid token."}
```

| Status | `code` | Why |
|---|---|---|
| 400 | `invalid` | The JSON cannot be read, or there is no such command. The message says where |
| 401 | `unauthorized` | No token, or one that is wrong, expired or revoked |
| 404 | `not_found` | No such address, or the file was fetched already |
| 405 | `invalid` | The address does not take this method, such as a `GET` where a `POST` belongs |

A [deploy hook](ci.md) has answers of its own.

A command can be at most 2 MB large. There is no limit on how often you may ask, but the state can be large: do not fetch it more often than you need it.
