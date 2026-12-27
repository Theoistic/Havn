# Restore Havn on a new server

Bring an installation back after its server was lost, from a backup of Havn's own data and your copy of the encryption key.

You need:

- a server with Docker, as for [a first installation](install.md)
- the backup target, and the key or password for it, or the folder with the backups
- the copy of the encryption key, `havn-recovery-key.txt`, that you stored as [Back up Havn itself](backup-havn.md#store-a-copy-of-the-encryption-key) says
- the archive of Havn, made as [Install Havn](install.md) says, of the version that made the backup or a newer one. An older version may not be able to read it

Without the copy of the key, a backup cannot be opened, by anybody.

A restored Havn holds back at first. It makes no backups by itself, and it writes and deletes nothing at the backup targets, because the old Havn may still use them. It can read there, so you bring the data of your apps back first, and then say that the new Havn [takes over](#have-it-take-over).

## Bring Havn back

**Restore before you install.** The installer starts Havn, which then makes an empty installation of its own, and Havn never restores over one that is there.

1. Unpack the archive of Havn on the new server, and put the copy of the key beside it.
2. In the unpacked folder, restore as root. From S3 storage:

   ```sh
   sudo ./havn restore --from s3://acme-backups/havn --user AKIAEXAMPLE --secret-file ./secret \
     --endpoint https://s3.example.com --region eu-north-1 \
     --key ./havn-recovery-key.txt --data-dir /var/lib/havn
   ```

   From an SFTP server:

   ```sh
   sudo ./havn restore --from sftp://nas.example.com/backups/havn --user havn --secret-file ./backup-key \
     --key ./havn-recovery-key.txt --data-dir /var/lib/havn
   ```

   From a folder:

   ```sh
   sudo ./havn restore --from /mnt/backups/havn --key ./havn-recovery-key.txt --data-dir /var/lib/havn
   ```

   Havn takes the newest backup, says how many files it restored, what is not among them, and what to do next.
3. Install Havn with the **same** `--url` and `--apps` as before, and the address of the new server. Passkeys only work under the name they were made for.

   ```sh
   sudo ./install.sh --url https://havn.example.com --apps apps.example.com --address 203.0.113.10
   ```

   If you kept a copy of `/etc/havn/havn.toml`, put it there first, change `public_address` in it, and run `sudo ./install.sh` without options instead. If you did not, write what you had changed, such as `time_zone`, into the new file and restart Havn. If you have buckets, that includes `storage_listen`: object storage is off without it.
4. Point the DNS records of Havn and of the apps at the new server.
5. Sign in with your passkey, as before.
6. Delete the copy of the key from the unpacked folder. Havn has it in its data directory now.

Changes from after the backup are missing. That is at most an hour, if backups worked until the end.

If Havn is on the new server already, stop it, move its data away, restore, and start it again:

```sh
sudo systemctl stop havn
sudo mv /var/lib/havn /var/lib/havn.new
sudo havn restore --from /mnt/backups/havn --key ./havn-recovery-key.txt --data-dir /var/lib/havn
sudo systemctl start havn
```

## Bring the data of your apps back

Havn starts the apps and databases of the lost server again by itself, but **empty**. Until it takes over, it makes no nightly backups, so the newest one in each list is from before the loss. It deletes none either.

It also looks at the backup target for what the old Havn sent there after the backup you restored, last night's for example, and puts it into the lists. Such a backup says **Found at the backup target**, with the time it was sent. If the old Havn sent several late and the newest first, the older ones get the time of the newer one: the higher number is always the newer backup. It does so each time it starts and once more when it takes over, but only for databases, volumes and buckets that it has. If a database or a bucket was made in the last hour before the loss, create it again with the same name before Havn takes over: then its backups are found too. A [volume](volumes.md) made again gets another name, so take its files from the target yourself. Files of a database, a volume or a bucket made after the backup you restored are never deleted there, because this Havn does not know them. Do that yourself once you do not need them. The backups of a database that was deleted before it still go 30 days after that.

Bring the data back in this order. The commands are for [the command line on the server](install.md#use-the-command-line-on-the-server).

1. **Code that was pushed to Havn.** An app that Havn built needs its image made again. Run `git push` once for each such app, or deploy it again if its code is in [a Git repository](git-repositories.md). Git has to be installed on the server.
2. **Databases.** Open each one under **Databases** and restore a backup over the live data. See [Backups of databases](database-backups.md).

   ```sh
   havn db:backups shop-db
   havn db:restore shop-db --backup 12 --over-live --yes
   ```

3. **Volumes.** Open each one from its app, and restore a backup over it. See [Backups of volumes](volume-backups.md).

   ```sh
   havn volumes:backups                          # every volume, with its newest backup
   havn volumes:restore shop-data-1a2b3c4d --backup 3 --over shop-data-1a2b3c4d --yes
   ```

4. **Buckets.** Put a copy back in the settings of each one. See [Copies of buckets](bucket-copies.md).

   ```sh
   havn storage:copies shop-files                # when each copy was made
   havn storage:put-back shop-files --copy 2026-12-19T03:10:00Z --yes
   ```

Backups of volumes that were never sent to a [backup target](backup-targets.md) were lost with the server. Once Havn has looked there, it takes them off its list, and the page of the volume says how many there were. A bucket that was never copied stays empty.

## Have it take over

> [!WARNING]
> Make sure first that the old Havn is off for good and does not start again. From now on the new one writes to the same backup targets, and two that do so overwrite and delete each other's backups.

Open **Admin > Havn itself** and press **Take over** in the notice **This Havn was restored from a backup**. Or on the server, with [the operator's token](tokens.md#use-the-operators-token):

```sh
havn backup:take-over --yes
```

If nobody does this for 2 days after the restore, the [alert](alerts.md) **Backups failing** is raised, because nothing is backed up until then.

Backups you made by hand meanwhile are copied to the target now. Havn's own data is backed up at the next full hour, and the nightly backups begin with the next night.

New backups get higher numbers than those the old Havn made, so they never replace a file that is there. What the old Havn made is kept for 14 days from when it was made, like the rest, and then deleted.

## Apps on other servers

If Havn has [other servers](servers.md), what runs on them never stopped, and their databases and volumes are still there. They connect to the new Havn by themselves once its address leads to the new server.

## Choose an older backup

If the newest backup cannot be read, `havn restore` says so and names others. Add the name of one to the address:

```sh
sudo ./havn restore --from /mnt/backups/havn/havn-backup-20261219T140000Z.havnbak \
  --key ./havn-recovery-key.txt --data-dir /var/lib/havn
```

## Make sure that the SFTP server is yours

Havn trusts the key that the SFTP server shows, and prints its fingerprint. If you wrote down the fingerprint that **Admin > Havn itself** showed, add `--host-key SHA256:…` to `havn restore`. Havn then signs in only if the server shows that key.

## Rehearse a restore on a spare server

A rehearsal, while the old Havn goes on, shows whether your backups are of use. It leaves those of the old Havn as they are, because a restored Havn holds back.

Restore there as above, without changing DNS, and do not have it take over. Without DNS your passkey does not work there, so use the command line on that server, with [the operator's token](tokens.md#use-the-operators-token):

```sh
sudo -i
export HAVN_TOKEN=$(. /etc/havn/havn.env; echo $HAVN_BOOTSTRAP_TOKEN)
havn db:backups shop-db
```

You can restore databases, volumes and buckets there as [above](#bring-the-data-of-your-apps-back). A backup that you take there by hand stays on that server.

The rehearsal starts your apps and their scheduled jobs, with their real secrets. If they send mail or talk to other services, they do it from there too. This Havn also sends its [alerts](alerts.md) through the same channels as the old one. So delete the server when you are done, or stop Havn and the containers on it.

## When it is refused

| Message | What to do |
|---|---|
| `… already holds an installation of Havn. Restore into an empty folder, or move that one away first.` | Havn was started here before. Move its data away, as above |
| `… was locked with the key …, which is not in the key file given.` | The key was changed after your copy was made, or the copy is of another installation. Use the copy from when the backup was made, or a newer one |
| `There is no backup of Havn in …`, `there is no backup of Havn there` | Check the path. It is the one that was set for Havn's own data, not the one for databases |
| `cannot get into …`, or another reason after `nothing was restored from …` | See [the messages of targets](backup-targets.md#when-it-does-not-work) |
