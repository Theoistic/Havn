# Volumes

Give a process disk that outlives its containers, for uploads and other files an app has to keep.

Everything a container writes to its own disk is gone when the container is replaced, and every deploy replaces it. If an app has to keep files on disk, add a volume. It belongs to one [process](processes.md) of the app and appears there as a folder.

Most apps need none: they keep their data in [a database](databases.md) or in [object storage](object-storage.md). Use object storage also to share files between processes or servers, because a volume belongs to one process on one server.

## Add a volume

The app has to run already, because the volume is made on the server where the process is.

1. Open the app, tab **Scaling and health**, and under **Volumes** press **Add a volume**.
2. Choose the **Process**. Under **Appears at**, type the folder where the process is to find it, such as `/var/lib/shop`.
3. Type the **Size in GiB** it is meant to hold, from 1 to 1,000, and press **Add volume**.
4. Go to the tab **Overview** and press **Restart** beside the process. It sees the volume from then on.

Or:

```sh
havn volumes:add shop web /var/lib/shop --size 10
havn ps:restart shop web        # it is there from the next restart
havn volumes:list shop
```

Each volume gets a name, made of the app, the folder and the time, such as `shop-var-lib-shop-6b26a988`. `volumes:list` prints it, and the other commands for volumes ask for it.

The demo has [an app with a volume](demo:/apps/reports/runtime).

### Which folder

Give a full path that begins with `/`. Havn refuses `/` itself, `/proc`, `/sys` and `/dev` with everything below them, a path with spaces, and a folder where the process has a volume already.

A new volume starts with what the image has in that folder, and with its owner. If your app does not run as root, make the folder in the image and give it to the app's user, or the app cannot write there:

```dockerfile
RUN mkdir -p /var/lib/shop && chown app:app /var/lib/shop
USER app
```

## Know what a volume does not do

- **The size is not a limit.** Docker cannot cap a volume. The page and `volumes:list` show how much of the size is used, but nothing stops the volume from growing past it, and no [alert](alerts.md) is sent. Havn refuses a new volume when the server has less free disk than the size.
- **It does not move.** Once a process has a volume, it runs on that server only. If the server is gone, the process cannot start elsewhere. See [Add and remove servers](servers.md).
- **More than one container has it open.** All replicas of the process share it, and at each deploy the old container and the new one do for a short while. If your program cannot share its files with a second copy of itself, run one replica of it and set the app to [stop the old containers first](deploys.md#stop-the-old-containers-first).
- **Only the process sees it.** [Scheduled jobs and one-off commands](jobs.md) and the [release command](release-command.md) do not.
- **Windows apps cannot have one.**

A volume stays as it is when you stop the app, deploy it or roll it back. A rollback does not bring back older files.

## Back it up

Every volume is backed up each night, and you have to switch nothing on. If the app keeps an SQLite database or a search index on the volume, there is one setting to change: see [Back up and restore volumes](volume-backups.md#pause-the-app-for-files-that-belong-together).

## Delete a volume

Under **Volumes**, press **Actions** beside it, then **Delete**, and then **Delete the volume and its data**. Or:

```sh
havn volumes:remove shop shop-var-lib-shop-6b26a988 --yes
```

Without `--yes` nothing is deleted.

> [!WARNING]
> There is no undo. Deleting an app deletes its volumes too. Only the backups are left, for 30 days more. They can be [restored into a new volume](volume-backups.md#into-a-new-volume).

The volume is gone from the app at once. If a container still has it open, the files stay until you restart the process, and are deleted then.

A volume on a server that you removed from Havn is only taken off the record, with **Take it off the record**. Its files stay on the disks of that server.

## When a volume is lost

If a server is removed and joins again without its old disks, its volumes are not there any more. The page then shows **Lost**, and the process does not start. Havn does not put an empty volume in its place, because the app would go on as if it had never kept anything.

Either [restore a backup over it](volume-backups.md#over-a-volume), or delete the volume to let the app start without it.
