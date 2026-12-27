# People and signing in

Invite people, sign in with passkeys, and end sessions. Everyone who signs in to Havn is an admin and can do everything: there are no roles, no teams and no single sign-on.

## Sign in

Havn has no passwords. You sign in with a passkey: a key that your browser, phone or security key keeps for this one website, and that you unlock with a fingerprint, your face or a PIN.

Open your Havn, press **Sign in with a passkey**, and do what the browser asks. After five failed attempts in a row from one address, Havn takes no more from there for 5 minutes.

## Become the first admin

As long as there is no admin yet, the [installer](install.md) prints a link, and so does Havn whenever it starts, in its log. The link works once, for an hour. A restart prints a new one, and the old one stops working.

Open it, give your name and your email address, name the passkey after the device it is on, and press **Make my passkey**. You are signed in.

## Invite somebody

1. Open **Admin > People** ([in the demo](demo:/admin/people)) and press **Invite a person**.
2. Type their email address and press **Send invitation**.
3. Copy the link that appears, and give it to them privately. Then press **I have passed it on**.

![The people who can sign in, and a request of an AI agent that waits for one of them.](../pictures/people.png)

The link works once, for 7 days. It is shown only now, and whoever opens it first can join. If an [email server](alert-channels.md#set-up-email) is set up, Havn also sends them the link, and the message above it says whether that worked.

Whoever opens the link gives a name, makes a passkey with **Make my passkey and join**, and is an admin from then on. The name is what others see, such as in the audit log, so no two people can have the same one.

If the link is lost, open **Actions** beside it in the list **Invitations** and choose **New link**. The old link stops working, and the new one lasts 7 days again. **Revoke**, in the same place, takes the invitation back.

On the server, [`havn people:invite`](cli.md#havn-people-invite) does the same with the [operator's token](tokens.md#use-the-operators-token). No other token can.

## Have more than one passkey

> [!WARNING]
> If you lose your only passkey, you cannot sign in. Add a second one, on another device or on a security key, and have at least two admins.

1. Open **Your account**: the round button with your initials, at the top right ([in the demo](demo:/account)).
2. On the card **Your passkeys**, press **Add a passkey**, name it and press **Add passkey**.
3. Do what the browser asks.

You can have 10. **Remove** beside a passkey stops it at once and for good. Sessions that are signed in go on. You cannot remove your last one.

A passkey belongs to the host name Havn is opened at, such as `havn.example.com`. If you move Havn to another name, the passkeys made for the old name do not work there, and everybody [needs a link](#get-back-in-without-a-passkey) to make another. Passkeys do not work at a bare IP address, and browsers want `https`, except on `localhost`.

## End sessions

Under **Your account**, the card **Where you are signed in** lists each browser with its address and when it was last active. **Sign out** ends one session, and **Sign out everywhere else** ends all but this one. **Sign out of Havn**, on the card **Sign out**, ends this one.

**Admin > Sessions** ([in the demo](demo:/admin/sessions)) is for everyone:

- **A session lasts** says how long somebody stays signed in without doing anything: 8 hours, 24 hours or 7 days. It is 24 hours unless you change it, and a change counts for sessions that start after it.
- **Sign everyone out** ends every session, yours too. Deploys, jobs and tokens go on.

A restart of Havn signs nobody out.

When your session ends while you work, you sign in again on the same page. What you had typed is still there.

## Remove somebody

Press **Remove** beside their name under **Admin > People**. Their sessions end at once and their passkeys stop working.

What they started goes on, and so do the tokens they made. Havn lists those tokens when it asks you to confirm: [revoke them](tokens.md#replace-or-revoke-a-token) if they should stop too. What they did stays in the [audit log](audit-log.md).

You cannot remove yourself, or the only person there is.

## Get back in without a passkey

If you lost all your passkeys, or Havn has moved to another name, whoever has root on the server can make you a link, with the [operator's token](tokens.md#use-the-operators-token):

```sh
sudo sh -c '. /etc/havn/havn.env; HAVN_TOKEN=$HAVN_BOOTSTRAP_TOKEN havn people:link tora@example.com'
```

The address is the one you have in Havn; [`havn people:list`](cli.md#havn-people-list) lists them all. The command prints a link that works once, for 7 days. Open it, name the new passkey and press **Make my passkey and sign in**. You are the same person as before, and the passkeys you had stay until you remove them. The [audit log](audit-log.md) says who made the link.

Without access to the server, ask another admin to remove you and invite you again.

## Choose how times are shown

On the card **How times are shown** under **Your account**, choose a time zone and a 24-hour or 12-hour clock. They hold for you, in every browser. Freeze windows and scheduled jobs go by [the time zone of your Havn](settings.md#time-zone) instead, and so does `havn logs`. The other commands and the HTTP API use UTC.

The card **What you are told** says how alerts reach you: see [alert channels](alert-channels.md).
