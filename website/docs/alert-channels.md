# Get alerts by email and chat

Send alerts to every admin by email, to a channel in Slack, Mattermost or Microsoft Teams, or to a program of your own.

What raises an alert is on [its own page](alerts.md). Here you say where it goes. You can set up one channel of each kind.

## Set up email

You need an email server that takes mail for you: the SMTP server of your email provider, with a user and a password.

1. Go to **Attention > Alert settings**. In the card **Where alerts go**, press **Set up** beside **Email**.
2. Fill in **Email server**, **User** and **Password**. **Sent from** is the address people see; the server has to allow your user to send from it. Leave **Encryption** and **Port** unless your provider says otherwise.
3. Press **Save**.
4. Press **Actions** beside **Email**, then **Send a test**. The test goes to you alone.

Each admin gets alerts at the address they were [invited](people.md) with. Invitations go out through this server too.

On the command line, where the test goes to every admin:

```sh
export HAVN_SMTP_PASSWORD='the password'
havn alerts:email --host smtp.example.com --user havn --from havn@example.com
havn alerts:test email     # waits, and fails if the test did not arrive
```

Add `--security tls` if the server encrypts from the start (usually port 465), or `--security none` for a relay of your own that asks for no login. Havn does not send a password over an unencrypted connection. The server's certificate has to be one that Havn's server trusts.

> [!NOTE]
> `havn alerts:email` and `havn alerts:address` carry a secret, so they need the [operator's token](tokens.md#use-the-operators-token) and refuse any token made under **Admin > Tokens**. The other commands on this page also take a token with the scope **Full**, but `havn alerts:remove` then waits until a person approves it.

## Set up Slack, Mattermost or Teams

Get an address from the chat first. Keep it secret: whoever has it can post there.

- **Slack** and **Mattermost**: add an incoming webhook to the channel that alerts should go to, and copy its address.
- **Microsoft Teams**: add the workflow "Post to a channel when a webhook request is received", and copy its address.

Then press **Set up** beside the chat, paste the address into **Address** and press **Save**. **Send a test** is under **Actions** beside it. Or:

```sh
havn alerts:address https://hooks.slack.com/services/...
havn alerts:test slack
```

Havn sees from the address which chat it is, and refuses an address of Slack or Teams that is given for another one. If it cannot tell, it asks for `--channel` with `slack`, `mattermost` or `teams`. To keep the address out of your shell's history, put it into the variable `HAVN_ALERT_ADDRESS` and leave it out of the command.

The passwords and addresses are stored encrypted with [Havn's key](security.md) and never shown again.

## Set up a program of your own

The channel **Webhook** posts each alert as JSON to an address you give, with `http` or `https`:

```sh
havn alerts:address https://hooks.example.com/havn --channel webhook
```

You can also give the address to `havn server`, with `--alert-webhook` or the variable `HAVN_ALERT_WEBHOOK` ([Settings](settings.md#options-of-havn-server)). It then wins over the one set on the page, and cannot be changed on the page.

This is what arrives, with `Content-Type: application/json`:

```json
{
  "id": "1797695580000.1.raised",
  "installation": "havn",
  "event": "raised",
  "for": "Every admin",
  "link": "https://havn.example.com/attention",
  "alert": {
    "id": 7,
    "rule": "App down",
    "level": "Critical",
    "title": "shop has nothing running",
    "text": "No container of it is running, so every request fails. Look at its last deploy, its logs, and whether a server has room for it.",
    "since_ms": 1797695520000
  }
}
```

| Field | What it says |
|---|---|
| `id` | The same each time this message is tried again. Drop one that you already have |
| `installation` | The name of this Havn |
| `event` | `raised`; `still_open`, once a day; `mute_ended`; `resolved`; or `test` |
| `for` | `Every admin`, or the person whose deploy failed |
| `alert.level` | `Critical` or `Warning` |
| `alert.since_ms` | When it began, in milliseconds since 1970 |
| `alert.how`, `alert.ended_ms` | Only with `resolved`: how it ended, and when |

A test has only `installation`, `event` and `text`. Answer with a status from 200 to 299 within 10 s. Anything else, a redirect included, counts as not delivered. The request is not signed, so use an address that is hard to guess.

## Choose what you are told yourself

Press the round button with your initials to open [your account page](demo:/account), and find the card **What you are told**. Every admin has one:

- **Email** and **Chat message** say which of the two are for you. Both are on at first.
- **Quiet hours** hold everything back, critical alerts too. What happened meanwhile is sent when they end. Choose the hours, in your own time zone, and press **Save quiet hours**.

A chat gets one message for everybody. It is held back only while none of the people it is for wants chat messages at that hour. The webhook always gets everything.

## Switch a channel off or remove it

| Under **Actions** in the card **Where alerts go** | Command | What happens |
|---|---|---|
| **Switch off**, **Switch on** | `havn alerts:off slack`, `havn alerts:on slack` | Nothing is sent, and the channel stays set up |
| **Change** | `havn alerts:address`, `havn alerts:email` | Another address or server takes the place of the old one |
| **Remove** | `havn alerts:remove slack --yes` | Havn forgets the address or the password |

Invitations still go out while **Email** is switched off. Once it is removed, Havn sends none, and you pass each invitation's link on yourself.

`havn alerts:channels` prints where alerts go and whether that works. After a test that failed it says `the last test did not arrive` until another test arrives, even if alerts have arrived since.

## When a message does not arrive

The channel then says **Failing**, with the reason, and the alert itself says who was not reached. Look at these first:

- **The sender**: many providers let a user send only from their own address.
- **The way out**: Havn's server must be able to reach the mail server or the chat. Some hosting providers block the ports for email.

Once you have put the cause right, send a test: **Failing** goes away when a message arrives again.

Havn tries again after 1 minute, 10 minutes, 1 hour, 4 hours and 12 hours, and at once when the channel works again. Then it gives the message up, but an alert that is still open is repeated every day anyway. A restart of Havn loses no message. If the mail server refuses the address of one admin, the others still get their email.

## What is left out of a message

An alert can quote what a build or an app printed. Before it is sent, Havn takes out what looks like a secret: the value after a name such as `password`, `token` or `API_KEY`, the login and the query in an address, and the whole command of a build that failed. It cannot know every secret, so do not have your builds print any. The page **Attention** shows the text as it is.

Havn's messages were never sent through the real Slack, Teams or Mattermost, nor through a real email provider: [What Havn does not do](limits.md) has the list. Send a test before you rely on a channel.
