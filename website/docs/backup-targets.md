# Keep backups on another server

Send copies of your databases, volumes, buckets and Havn's own data to S3-compatible storage or an SFTP server, so that losing a server does not lose them.

Until you set this up, all backups are on the disk of the server Havn runs on. If that disk fails, they are lost with it.

There are two targets, and each is set by itself:

| Target | What goes there | Where you set it |
|---|---|---|
| For your apps' data | Backups of databases and volumes, and copies of buckets | **Databases**, on the card **How backups work** |
| For Havn's own data | Apps, variables, people, certificates and the audit log | **Admin > Havn itself**, on the card **Havn's own data** |

Set both. They can be the same server or storage account, each with a path of its own. This page is about the first one, and about what the two have in common. How to set the second is in [Back up Havn itself](backup-havn.md).

## Set the target for databases, volumes and buckets

1. Open **Databases** ([in the demo](demo:/databases)) and press **Set where backups go**.
2. Under **Backup target**, type the address, such as `s3://acme-backups/databases` or `sftp://nas.example.com/databases`.
3. Fill in how Havn signs in there. The fields depend on the address: see [S3 storage](#fill-in-s3-storage) and [SFTP server](#fill-in-an-sftp-server).
4. Press **Save**. Havn signs in and starts to copy at once, also the backups that were made before. Buckets follow at 03:10.

The card then says **Copied to** with the address.

On the command line, this is for S3 storage. The file holds the secret of the access key and nothing else:

```sh
havn db:copy-to s3://acme-backups/databases --user AKIAEXAMPLE --secret-file ./secret \
  --endpoint https://s3.example.com --region eu-north-1
```

And this is for an SFTP server, with a private key:

```sh
havn db:copy-to sftp://nas.example.com/databases --user havn --secret-file ./backup-key
```

In a script, put the secret into the variable `HAVN_TARGET_SECRET` instead. There is a `--secret` option as well, but what you give there stays in the history of your shell.

## Fill in S3 storage

Any storage with the S3 interface can be used. The bucket has to exist. The address is `s3://`, the name of the bucket, and a path in it.

| Field | What to type |
|---|---|
| **Access key** and **Secret key** | A key that may read, write, list and delete under that path |
| **Endpoint** | Where the storage answers, such as `https://s3.example.com`. Leave it empty for Amazon S3 |
| **Region** | The region of the bucket. Empty means `us-east-1` |

If your provider puts the name of the bucket in front of the host name, write the endpoint that way, such as `https://acme-backups.s3.example.com`.

Do not use a bucket in [Havn's own object storage](object-storage.md): it is on the very server whose loss the copies are for.

## Fill in an SFTP server

The address is `sftp://`, the host name and the full path of a folder. Havn makes the folder if it is missing.

| Address | Where that is |
|---|---|
| `sftp://nas.example.com/backups/havn` | The folder `/backups/havn` |
| `sftp://nas.example.com/~/havn` | The folder `havn` in the user's home folder |
| `sftp://nas.example.com:2222/backups/havn` | The same as the first, on port 2222 instead of 22 |

The user has a field of its own and does not belong in the address. Under **Sign in with**, choose **A password** or **A private key**. Paste the whole file of the private key, from its BEGIN line to its END line. A key with a passphrase cannot be used.

The first time Havn signs in, it notes the fingerprint of the server's key and shows it on the card, next to **Way in**. Compare it with that of your server. If the server ever shows another key, Havn does not sign in and says so. If you have set that server up again yourself, save the target again, and its new key counts.

## Know when copies are sent

- **Backups of databases and volumes** are sent when each is done, one after the other, databases first. While a very large volume is being sent, later backups wait.
- **Buckets** are copied every night at 03:10. Only new and changed objects are sent. See [Copies of buckets](bucket-copies.md).
- **Havn's own data** is sent every hour, on the hour.

If the target cannot be reached, backups are still made, and wait on the server Havn runs on. Havn tries again every 10 minutes, or at the next full hour for its own data. The page **Databases**, or the card **Havn's own data**, says since when and why, and the alert **Backups failing** is raised. See [Alerts](alerts.md).

Copies are deleted after 14 days, like the backups they were made from. Of the backups of a volume that are at the target, only the newest also stays on the server Havn runs on. To restore an older one, Havn fetches it back.

## Protect what is at the target

> [!WARNING]
> **Give each installation of Havn a path of its own.** Two that write to the same address take each other's files for their own, and delete them.

A Havn that you [restored from a backup](restore-havn.md) has the targets of the one it was made from. It only reads there until you say that it [takes over](restore-havn.md#have-it-take-over).

Havn does not encrypt the backups of databases and volumes and the copies of buckets. Whoever can read the target can read your data. Restrict who can, or use storage that encrypts what it keeps. Havn's own backups are different: they are locked with [the encryption key](backup-havn.md#store-a-copy-of-the-encryption-key) before they leave.

The access key, password or private key you type is stored encrypted, and is never shown again.

If the access key may write but not delete, copies are still made. The page says that old ones cannot be deleted, and they take up space until you delete them.

## Change the target, or stop copying

Press **Change where backups go** and save another address. To stop, press **Stop copying**, or:

```sh
havn db:copy-stop --yes
```

In both cases, what is at the old place stays there, and Havn no longer deletes anything from it. Backups of volumes and copies of buckets that are only at the old place disappear from Havn's lists, and Havn cannot restore them any more. Before you save or stop, the web UI says how many backups of volumes that would be.

If only the key or the password changed, save the same address with the new one. Nothing is sent twice. Another endpoint, or another user on an SFTP server, counts as another place, even with the same address.

## When it does not work

The message on the page is what the other side answered. The usual ones:

| Message | What to do |
|---|---|
| `it does not know the access key`, `the secret does not belong to the access key` | Copy both again from your provider |
| `the access key may not do this in the bucket …` | Give the key the right to read, write, list and delete |
| `there is no bucket called … there` | Make the bucket, or check its name and the endpoint |
| `the bucket … is in the region …: set that` | Type that region |
| `this server's clock is wrong by more than 15 minutes` | Set the clock of Havn's server, for example with NTP |
| `it refused the password of the user …`, `it refused the private key of the user …` | Check the user, and that the server allows this way to sign in |
| `the private key cannot be read: it has a passphrase, or is not a whole OpenSSH or PEM key` | Make a key without a passphrase for this, and paste the whole file |
| `it showed another host key than the first time …` | Find out why before you do anything else: another machine may be answering |
| `… did not arrive whole: is the disk there full?` | Make room on the SFTP server |

Which kinds of storage this was tried with is in [What Havn does not do](limits.md#never-tried-against-the-real-thing).
