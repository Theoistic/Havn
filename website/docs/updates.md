# Update Havn

Install a newer version of Havn, on its own server and on the others, and go back if it does not work.

Containers keep running during an update. Havn itself restarts, and its proxy with it: for about 20 seconds, nothing answers at the web UI, the API, object storage and the addresses of your apps. Choose a quiet moment.

There are two ways:

- **[By hand](#update-by-hand)**, with the archive of the new version. This is the way for a Havn that you built yourself, as [Install Havn on a server](install.md#build-the-archive) says.
- **[From the web UI](#update-from-the-web-ui)**, if [the installer](install.md) set Havn up and it was built with a release key. A new version is checked with that key, so a build without one never looks for updates.

If you do not know which is yours, look at the card **Version and updates** on [Admin > Havn itself](demo:/admin/system). It says so if Havn cannot look for updates or cannot update itself here: then update by hand.

## Update by hand

1. Make or fetch the archive of the new version, as [Install Havn on a server](install.md#get-the-archive) says, and unpack it on the server.
2. Copy the data directory, if you may want to go back. An older Havn may not be able to read what a newer one has saved.

   ```sh
   sudo systemctl stop havn
   sudo cp -a /var/lib/havn /var/lib/havn.before
   ```

   Object storage is in there too, so make sure that there is room. Nothing answers from here until the next step is done.
3. In the unpacked folder, run the installer without options:

   ```sh
   sudo ./install.sh
   ```

Your settings and data stay. `/etc/havn/havn.toml` is not touched. New settings are explained in `/etc/havn/havn.toml.example`, which is replaced.

If you started Havn yourself, without the installer, stop it, replace the program `havn`, and start it again. Its apps keep running meanwhile, but nobody reaches them through Havn's proxy.

## Update from the web UI

1. Open **Admin > Havn itself**. Havn looks for a new version once a day. To look now, press **Check for updates**.
2. Press **Update to …** with the new version, read what it changes, and press **Update now**. If the notes say that the service changed, [update by hand](#update-by-hand) instead.
3. Reload the page once Havn is back. Do the same with other pages that were open.

With the command line:

```sh
havn update --check    # only looks
havn update            # installs it, and waits until it runs
```

An update is refused while a deploy or a backup of Havn itself is under way, and Havn says which. Wait for it to end and try again.

### If the new version does not work

The new version has five minutes to be ready, and then has to run for 30 seconds. If it does not, Havn puts the version before back, with everything it knew before the update, and the card says why. Until then nothing answers, which can take some minutes. Stopping Havn or rebooting the server in that time does not count against the new version.

## Update the other servers

Havn does not update its [other servers](servers.md). After Havn itself, do it on each of them: unpack the new archive there and run `sudo ./install.sh` without options. The apps there go on meanwhile.

An older agent still works if it is of Havn's own series or of the one before: with a Havn of 0.2.3, that is every 0.2 and every 0.1. The alert **Agent behind** reminds you to update it. An agent of an older series is refused, and so is one of another major version, 0.9 with a Havn of 1.0. The containers there keep running, but neither Havn nor visitors reach them until you update the agent. When you update from the web UI, the question before it names the servers this would happen to.

## Go back to the version before

> [!WARNING]
> This loses everything Havn noted since the update: deploys, new variables, new people. Containers that were started since are removed, and those from before are started again.

**After an update by hand**, put your copy in the place of the data directory. Then install the older version, in the folder of its archive:

```sh
sudo systemctl stop havn
sudo mv /var/lib/havn /var/lib/havn.newer
sudo mv /var/lib/havn.before /var/lib/havn
sudo ./install.sh
```

**After an update from the web UI** or with `havn update`, the program from before and what Havn knew then are kept until the next update. Run this on the server as root:

```sh
mv /usr/local/bin/havn.previous /usr/local/bin/havn &&
systemctl stop havn &&
cp /var/lib/havn/before-update/* /var/lib/havn/ &&
systemctl start havn
```

If the first command finds no such file, there is nothing to go back to, and the others do not run.

## After an update

- New kinds of [alerts](alerts.md) come switched on, so Havn may report a problem that was there before.
- The command `havn` on the server is updated with Havn. If you use it on your own computer or [in CI](ci.md#get-the-havn-program-into-the-job), replace it there too.

## Where updates come from

A build with a release key also knows the address where its releases are published. `update_from` in [havn.toml](settings.md) names another one, such as a copy on your own web server. What is there has to be signed with the same key, and Havn checks the signature, the size and the checksum before it runs anything.
