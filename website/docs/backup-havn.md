# Back up Havn itself

Keep what Havn knows, and the key that opens it, somewhere else than on the server, so that you can bring everything back if the server is lost.

Two things have to be stored elsewhere, and one without the other is of no use:

1. **Havn's own data.** Once you have said where to, Havn backs it up every hour.
2. **The encryption key** that these backups and every secret are locked with. You store the copy yourself.

This is about what Havn knows, not about the data of your apps. The backups of databases and volumes and the copies of buckets have [a target of their own](backup-targets.md).

On [Admin > Havn itself](demo:/admin/system), the card **If the server that runs Havn (…) died today** says what is still missing. When both are done and the first [restore test](#see-whether-a-backup-can-be-restored) has passed, which runs on Sundays, it says **Nothing would be lost for good.**

![The page Havn itself, with the card that says what would be lost if the server died today.](../pictures/havn-itself.png)

## Set where Havn's own data goes

1. Open **Admin > Havn itself** and find the card **Havn's own data**.
2. Type a **Backup target**. It is one of three:
   - S3 storage, such as `s3://acme-backups/havn`
   - an SFTP server, such as `sftp://nas.example.com/backups/havn`
   - a folder on another disk or a network share, such as `/mnt/backups/havn`. It has to exist already
3. Fill in how Havn signs in there, if it is not a folder, and press **Save target**.

With the command line:

```sh
havn backup:target s3://acme-backups/havn --user AKIAEXAMPLE --secret-file ./secret \
  --endpoint https://s3.example.com --region eu-north-1
```

The fields and options for S3 and SFTP are explained in [Keep backups on another server](backup-targets.md#fill-in-s3-storage). A folder on the server's own disk would be lost with the server, and one inside Havn's data directory is refused.

The first backup is made at once. After that, Havn makes one every hour, on the hour. To make one now, press **Back up now** or run `havn backup:now`, which waits for its end. It is refused while another one is under way.

## Store a copy of the encryption key

The key is a small file on the server, `havn.key` in [the data directory](data-directory.md). Without it, nobody can open a backup of Havn or read a stored secret, and nobody can make the key again. That is why it is never in a backup, and never shown in the web UI.

On the server, this command prints it. It needs root:

```sh
sudo havn key:export --config /etc/havn/havn.toml > havn-recovery-key.txt
```

Copy the file off the server and delete it there. Until you do, other users of the server may be able to read it, because the shell makes it like any other file. If you can sign in to the server as root with SSH, run the command from your own computer instead, and the file is made there:

```sh
ssh root@havn.example.com havn key:export --config /etc/havn/havn.toml > havn-recovery-key.txt
```

Keep the file where you keep passwords, such as a password manager. Do not put it next to the backups: whoever has both can read every secret.

Store with it what it takes to reach the backups when Havn is gone. The card **Rebuilding on a new server**, on the same page, shows the command that restores, with the address and the user. The secret key, password or private key for the target is not in it: keep that too.

Then press **I have stored a copy elsewhere** on the card **If the server that runs Havn (…) died today**. Havn cannot check that. After a year it asks again whether the copy is still there.

## What is in a backup, and what is not

A backup holds Havn's data directory, compressed and locked with the encryption key:

- apps with their releases, variables, domains, processes and jobs
- people, tokens, rules, alerts and the audit log
- certificates, and passwords of databases
- figures and logs that Havn kept
- backups of databases that are not at [the target for databases](backup-targets.md) yet

Not in it:

- the encryption key
- databases themselves, and what is in volumes and buckets. Their backups have a target of their own: see [Keep backups on another server](backup-targets.md)
- code that was pushed to Havn. Push it again after a restore
- images that Havn built. They are built again
- the settings file `/etc/havn/havn.toml`. Keep a copy of it, if you changed it

Backups are kept for 14 days. The newest one is always kept, however old it is.

A backup for S3 or SFTP is first written on Havn's server, so its disk needs room for one.

## See whether a backup can be restored

Every Sunday at 04:00, Havn fetches its newest backup from the target, unlocks it and reads it through to the end. The answer is on the card **If the server that runs Havn (…) died today**, under **Was a restore ever tested?** If the backup cannot be read, Havn tries again after each new one until one can.

This test does not start a second Havn from the backup. To see a restore from beginning to end, [rehearse one on a spare server](restore-havn.md#rehearse-a-restore-on-a-spare-server).

## When a backup fails

The card **Havn's own data** then says since when backups fail and why, and the alert **Backups failing** is raised. Havn tries again at the next full hour. `havn backup:now` prints the same reason.

| Message | What to do |
|---|---|
| `the folder does not exist. Is the disk or share mounted?` | Mount it, or make the folder |
| `Havn restarted while it was copying to …` | Nothing. The next backup is made as usual |
| Something about the key, the password or the server | See [the messages of targets](backup-targets.md#when-it-does-not-work) |

No backup is made while [an update](updates.md) runs. One whose hour came meanwhile is made afterwards.

## Change the encryption key

Do this if somebody may have seen the key. On the card **Encryption key**, press **Change the key**. Havn makes a new one and locks every stored secret with it again.

The copy you stored no longer opens new backups, so export the key and store it again at once. The file still holds the earlier keys, so it also opens backups made before the change.

> [!WARNING]
> A new key does not protect what was already read. If somebody had both the old key and a backup, change the passwords and tokens that were in it as well.
