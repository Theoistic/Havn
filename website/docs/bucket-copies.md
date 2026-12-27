# Copies of buckets

Copy buckets to another server every night, and put back what was deleted or changed. What is in buckets is not in Havn's own backups, so without copies it is lost with the server's disk.

## Start copying

Buckets are copied to the same place as the backups of databases and volumes, [the backup target](backup-targets.md). If you have none yet, open **Databases** and press **Set where backups go**.

From then on every bucket is copied every night at 03:10, new buckets too. You need not switch anything on.

To copy one right away, open **Databases**, then **Object storage**, press **Manage** on the bucket and then **Copy it now**. Or:

```sh
havn storage:copy invoice-pdfs
```

A copy is kept for 14 days. You can put back what the bucket held at any of them, also objects that were deleted or changed since.

Only the objects that are new or changed since the last copy are sent. The bucket can be used meanwhile. An object that is replaced during the copy is in it as it was when its turn came.

## Check that it works

On the page **Object storage**, the table of buckets has a column **Last copy**, and the card **Where the bytes are** says where copies go and which buckets are left out. Or:

```sh
havn storage:list
```

If a bucket cannot be copied, its settings under **Manage** say why and since when, and [an alert](alerts.md) is raised. Havn tries again every 10 minutes. If the login at the target may write but not delete, new copies are made all the same, and the page says that old ones cannot be deleted.

## Leave a bucket out

Under **Manage**, press **Stop copying it**, for example for a bucket with files that are easily made again. Its copies are kept until 14 days after the last one. **Copy it every night** starts it again, with a copy at once. Or:

```sh
havn storage:copy-stop invoice-pdfs --yes
havn storage:copy-start invoice-pdfs
```

## Put a bucket back

Open the bucket's settings with **Manage**. Under **Copies**, pick the time to go back to, press **Put back**, and confirm. Or:

```sh
havn storage:copies invoice-pdfs    # the time of each copy
havn storage:put-back invoice-pdfs --copy 2026-12-19T03:10:00Z --yes
```

Give the time as `havn storage:copies` prints it. This is what happens to each object:

- **Deleted or changed since that copy:** it is as it was then. What was written over it since is lost, unless a later copy has it: press **Copy it now** first to be sure.
- **Added since:** it stays.

The bucket can be used meanwhile, and its size limit does not hold for what comes back. The bucket's settings say how it ended. If objects cannot be put back, Havn gives up after ten of them, and what came back until then stays. Put the same copy back again to go on from there.

> [!NOTE]
> An object that comes back has the age it had. If the bucket [deletes objects by age](object-storage.md#delete-old-objects-by-age), old ones are deleted again the next night. Press **Stop deleting by age** first.

There is no way to fetch a single object from a copy in Havn. Put the bucket back, or take the file from [the backup target](#what-is-at-the-backup-target).

## Bring back a deleted bucket

The copies of a deleted bucket stay for 14 days. The card **Where the bytes are** names such buckets and the day their copies are deleted. Create a bucket with the same name, open its settings and put it back.

## After losing the server

When you have [restored Havn](restore-havn.md) on a new server, the buckets are there, with their settings and keys, but empty. Put each one back before you have that Havn [take over](restore-havn.md#have-it-take-over). Until then it copies no bucket and deletes no copy, so the newest copy is from before the loss.

Once it has taken over, it copies every bucket each night, also an empty one. If you put a bucket back only then, choose the newest copy from before the loss, within 14 days of when it was made.

## What is at the backup target

| File | What it is |
|---|---|
| `buckets/<bucket>/objects/<file>` | One object as it was written once |
| `buckets/<bucket>/copies/<moment>.json` | What the bucket held at that moment: which file is which object |
| `buckets/<bucket>/gone.json` | Since when each file is no longer in the bucket. Havn deletes it 14 days later |

To find the file of one object, open the list of the copy and look for the object's name, which is its `key`. `data` beside it is the name of the file in `objects`.

The files are not encrypted. Whoever can read the backup target can read them, so give it to Havn alone.

If you change to another target, or stop copying altogether, the copies at the old one stay there. Havn does not delete them any more, and no longer offers to put a bucket back from them.
