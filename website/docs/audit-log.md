# The audit log

See who changed what, when and from where, whether it was a person, a program or Havn itself.

## Look something up

Open **Admin > Audit log** ([in the demo](demo:/admin/audit)). The newest entry is at the top. **Details** opens an entry and also shows the address it came from and, for some, the reason a program gave or another remark.

The card **Find** narrows the list by a word, by who did it, by how it arrived, by outcome and by time. **Clear the filters** shows everything again.

| Column | What it says |
|---|---|
| **When** | In the time zone you [chose for yourself](people.md#choose-how-times-are-shown) |
| **Who** | A person, the name of a [token](tokens.md), or Havn |
| **How** | Web UI, CLI, API, git push, Agent or Havn |
| **Did** | The name of the action, such as `deploy` or `rollback` |
| **To** | The app, database, person or other thing it was about |
| **Outcome** | Succeeded, Failed, Waiting or Denied |

**Succeeded** means that Havn took it on. A deploy that fails later gets a second entry, `deploy` by Havn, with **Failed** and the reason. So does one that Havn calls off because a newer deploy takes its place. A backup that fails later has no second entry: how it ended is on its own page. **Failed** and **Denied** come with the reason. Denied means that it was not allowed, or that a person said no. **Waiting** means that a person has to [approve it](tokens.md#decide-on-a-request) first. Once somebody does, another entry names them.

> [!NOTE]
> The filters only look at the entries that are loaded: the newest 200 at first. If you do not find something, press **Load 50 older**, or search [the file](#read-the-file).

## Find the entries that matter most

| Action | What happened |
|---|---|
| `sign_in_attempt` | Somebody signed in, or tried to |
| `accept_invitation` | Somebody joined with an invitation |
| `make_passkey_link` | A link was made with which somebody who is in Havn already [makes another passkey](people.md#get-back-in-without-a-passkey) |
| `create_token` | A token was made |
| `approve_request`, `approve_deploy` | Somebody approved what waited |
| `reveal_secret`, `reveal_database_password` | Somebody looked at the value of a secret variable, or at the password of a database |
| `rule_off` | A rule for deploys was switched off |
| `deploy_during_freeze` | Somebody chose **Deploy anyway** in a freeze window |
| `deploy_despite_scan` | Somebody deployed an image that its scan had stopped |

## Know what is written

Everything that a person or a program changes is written, also when it was refused or failed. So are attempts to sign in, looking at a secret, downloading a backup, and exporting this log.

These are not written: looking at pages, reading or exporting an app's logs, signing out, changing how times are shown, and what runs on a schedule, such as jobs and nightly backups.

An entry says what was asked for, such as 3 replicas for `web`, but not what it was before. One about a variable has its name and never its value. One about a query has the first 120 characters of it. A one-off command, or one run in a container, is written with its whole text, so do not type a password into one.

## Save it as a file

At the top of the page, press the button that says how many entries it exports, such as **Export 200 entries as CSV**. It saves the loaded entries that the filters show. To get more, load older entries first. The page holds at most 2,200.

## Read the file

The command line has no command for the audit log, but you can read its file on the server. It is `audit.jsonl` in the [data directory](data-directory.md), and holds every entry since Havn was installed: one on each line, as JSON, with the newest at the end.

```sh
sudo tail -n 100 /var/lib/havn/audit.jsonl
sudo grep '"action":"rollback"' /var/lib/havn/audit.jsonl
```

The time is `at`, in milliseconds since 1970, in UTC.

Havn only adds to this file and never deletes from it. No admin can change an entry in the web UI. Somebody with root on the server can change the file, like any other. Havn's [own backups](backup-havn.md) contain it.

If the disk is full or the file cannot be written for another reason, Havn keeps the entries and tries again until they are written.
