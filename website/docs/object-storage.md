# Object storage

Keep files in buckets that your apps and tools reach with the S3 protocol, the one of Amazon S3. Uploads, pictures and exports then live outside the app's containers, on the disk of the server Havn runs on.

## Turn it on

Object storage is off until you turn it on.

1. Point a name of its own, such as `s3.example.com`, at the server with an A record.
2. Add two lines to [the settings](settings.md#change-a-setting) in `/etc/havn/havn.toml`:

   ```toml
   storage_listen = "127.0.0.1:7090"
   storage_url = "https://s3.example.com"
   ```

3. Restart Havn. Visitors of your apps get no answer for some seconds:

   ```sh
   sudo systemctl restart havn
   ```

`storage_url` is the address that apps and tools are told to use. If it starts with `https://` and Havn's [proxy](domains.md) runs, the proxy serves it and gets the certificate. `storage_listen` is where Havn listens for the requests.

> [!NOTE]
> Apps run in containers and cannot reach `localhost` or `127.0.0.1` of the server. With such an address, linked apps cannot use their buckets, and the bucket's settings say so. After you have changed the address, deploy the apps that are linked already once more.

Without `storage_url`, the address is `http://` with the address and port of `storage_listen`, if that is one address of the server. For `0.0.0.0` and `127.0.0.1` it is `http://localhost` with the port.

To try object storage on your own computer, run `havn server --storage`. It then listens on `127.0.0.1:7090`, and its address is `http://localhost:7090`.

## Create a bucket

Open **Databases**, then **Object storage**. Under **New bucket** type a name and press **Create bucket**.

![The buckets with their sizes and last copy, and the form for a new one.](../pictures/storage.png)

Or, on the command line:

```sh
havn storage:create invoice-pdfs
havn storage:list                   # every bucket: objects, size, newest copy
```

A name has 3 to 63 lower-case letters, digits and dashes, and cannot be changed later. A new bucket is private and empty.

## Give a bucket to an app

1. Press **Manage** on the bucket.
2. Pick the app under **Link an app** and press **Link**.

The app gets a key of its own for this bucket alone, and is restarted with these variables:

| Variable | What is in it |
|---|---|
| `S3_ENDPOINT`, `AWS_ENDPOINT_URL_S3` | The address of the object storage |
| `S3_BUCKET` | The name of the bucket |
| `S3_REGION`, `AWS_REGION` | `us-east-1` |
| `S3_ACCESS_KEY_ID`, `AWS_ACCESS_KEY_ID` | The access key |
| `S3_SECRET_ACCESS_KEY`, `AWS_SECRET_ACCESS_KEY` | Its secret |

Amazon's libraries read the `AWS_` names by themselves. Tell the library to use path-style addressing, which many call `forcePathStyle`.

An app can be linked to one bucket. **Unlink** takes the key away at once and restarts the app without the variables. What is in the bucket stays.

Both restarts work like a deploy. If one fails, do [the same as with a database](databases.md#if-an-app-was-not-restarted).

## Use it with other tools

Make an access key first. On the page **Object storage**, under **Access keys**, say **What it is for**, pick what it **Opens** and what **It may** do, and press **Create key**. Prefer a key for one bucket: it cannot touch the others. Or:

```sh
havn storage:key invoice-pdfs --label billing
havn storage:key invoice-pdfs --label reports --read-only
```

The secret is shown once, and the web UI hides it after two minutes. If it is lost, rotate the key to get a new one.

Any S3 client works that can use path-style addressing. With Amazon's `aws` command line:

```sh
export AWS_ACCESS_KEY_ID=HAVN...
export AWS_SECRET_ACCESS_KEY=...
export AWS_REGION=us-east-1
aws configure set default.s3.addressing_style path
aws --endpoint-url https://s3.example.com s3 cp invoice.pdf s3://invoice-pdfs/2026/invoice.pdf
aws --endpoint-url https://s3.example.com s3 ls s3://invoice-pdfs/2026/
```

With `rclone`, which uses path-style addressing by itself here:

```sh
export RCLONE_CONFIG_HAVN_TYPE=s3
export RCLONE_CONFIG_HAVN_PROVIDER=Other
export RCLONE_CONFIG_HAVN_ENDPOINT=https://s3.example.com
export RCLONE_CONFIG_HAVN_ACCESS_KEY_ID=HAVN...
export RCLONE_CONFIG_HAVN_SECRET_ACCESS_KEY=...
rclone copy ./invoices havn:invoice-pdfs/2026
```

Amazon's library for Python, `boto3`, makes presigned addresses with an old kind of signature when it is told an `endpoint_url`, and Havn refuses those. Ask it for version 4:

```text
import boto3
from botocore.config import Config

config = Config(signature_version="s3v4", s3={"addressing_style": "path"})
s3 = boto3.client("s3", endpoint_url="https://s3.example.com", region_name="us-east-1", config=config)
s3.generate_presigned_url("get_object", Params={"Bucket": "invoice-pdfs", "Key": "2026/invoice.pdf"}, ExpiresIn=600)
```

### Rotate or revoke a key

Both are under **Actions** beside the key.

- **Rotate** gives a key a new secret. The old one is refused from the next request on. If the key belongs to a linked app, the app is restarted with the new secret. Look at the app afterwards: if [the restart failed](databases.md#if-an-app-was-not-restarted), it runs on with the old one.
- **Revoke** ends a key for good. The key of a linked app cannot be revoked: unlink the app instead.

**Last used** shows which keys nobody needs. Those not used for 90 days are marked.

## Make a bucket public

Press **Manage** on the bucket, then **Make it public**. Anyone who has the address of an object can then read it without a key, at `https://s3.example.com/shop-media/logo.png` for example. Listing the bucket and writing to it still need a key. **Make it private** closes it again, and every link to an object in it stops working.

## Limit its size

Under **Manage**, type a **Size limit, in GiB** and press **Save the limit**. An upload that would pass the limit is refused. What is in the bucket is never deleted for it. The page warns when a bucket is 90% full.

## Delete old objects by age

Under **Manage**, fill in **Delete objects older than, in days** and press **Set the rule**. Or:

```sh
havn storage:expire invoice-pdfs --days 365 --yes
havn storage:expire invoice-pdfs --never
```

Every night at 03:10, starting tonight, Havn deletes the objects that were last written longer ago than that. Only [a copy of the bucket](bucket-copies.md) brings them back.

## Empty or delete a bucket

Both are under **Manage**. **Empty it** deletes every object at once, after you typed the name. **Delete the bucket** works when it is empty and no app uses it. The keys that open only this bucket go with it.

## Keep it safe

What is in buckets is on the server Havn runs on, in the folder `storage` of [the data directory](data-directory.md), and is not in [Havn's own backups](backup-havn.md). Set up [copies of buckets](bucket-copies.md) on another server.

Object storage is part of the Havn program. While Havn restarts, during an [update](updates.md) for example, it does not answer for about 20 seconds.

## What of S3 is served

| For | Operations |
|---|---|
| Buckets | ListBuckets (those the key opens), HeadBucket, GetBucketLocation |
| Listing | ListObjects, ListObjectsV2, with prefix, delimiter and pages of up to 1,000 |
| Objects | PutObject, GetObject with ranges, HeadObject, CopyObject, DeleteObject, DeleteObjects |
| Large uploads | Multipart: create, upload part, list parts, list uploads, complete, abort |
| Signatures | AWS Signature Version 4, in the header or as a presigned address |
| Conditions | `If-Match` and `If-None-Match` when putting, copying and completing: 412 if it does not hold, 404 for `If-Match` on a key that is not there |

These headers of an upload are kept, 8 KiB in all, and given back with the object: `Content-Type`, `Cache-Control`, `Content-Disposition`, `Content-Encoding`, `Content-Language`, `Expires`, and those that begin with `x-amz-meta-`.

Everything else is refused, most of it with the error `NotImplemented`. In particular:

- Buckets are made and deleted in Havn, never over S3. A tool that tries gets `AccessDenied`, or `BucketAlreadyOwnedByYou` if it asks for one that its key can write to.
- The bucket is the first part of the path (`https://s3.example.com/invoice-pdfs/…`), not part of the name (`https://invoice-pdfs.s3.example.com/…`).
- There are no versions of objects, and no access lists or policies.
- There are no CORS rules. A web page can show pictures from a bucket and link to its objects, but a script on the page can neither upload to the bucket nor read from it, not even with a presigned address. Send the file through your app.
- An upload that asks for something Havn does not do for an object is refused with `NotImplemented`: access for others (`x-amz-acl`), another storage class than `STANDARD`, encryption with a key of yours or of a key service, tags, and a lock against deletion. Only `public-read` is taken in a bucket that is [public](#make-a-bucket-public) anyway.
- An object cannot be copied in parts (UploadPartCopy), which some tools do with large ones.
- A multipart upload that nobody touches for 7 days is thrown away.

## If a bucket cannot be read

Each bucket has a small file, `generation`, that names the folder with its objects. The folder is beside the file, and its name is 32 letters and digits. If the file is missing, for example because only a part of the disk was restored, Havn takes the folder that is there and writes the file again. Its log says so.

If the file is damaged, or is missing beside more than one such folder, Havn starts without the bucket, leaves its files alone and answers requests for it with an error. The log names the file. Write the name of the folder with the bucket's objects into it, and restart Havn.

Files that Havn cannot match to an object when it starts stay on the disk. The log names the folder they are in.

So does the folder of a bucket that Havn does not have, for example after an older backup of Havn was restored on the same disk. It is called `bucket-` and the name of the bucket. [Create a bucket](#create-a-bucket) with that name, and its objects are there again.

The demo has [five buckets](demo:/storage) to look at.
