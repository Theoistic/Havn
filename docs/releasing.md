# Making a release

Havn updates itself from the releases of this repository on GitHub. Once a day an installation looks at the newest one, and an admin installs it with a button or with `havn update`. What an admin sees is in [Update Havn](../website/docs/updates.md).

A release is signed on your own computer, with a key that GitHub never has. An installation takes nothing that is not signed with it, so whoever gets into the repository or its workflows cannot send a program of their own to every server.

## Once: make the release key

There is no key yet: `packaging/release.toml` is empty, and a Havn built like that never looks for a newer version. Make the key before the first release, because only a Havn that was built with it can update itself:

```sh
cargo xtask release-key ../havn-release.key --feed https://github.com/Theoistic/Havn/releases/latest/download
```

- **The private key** is in `../havn-release.key`, outside the repository. Keep a copy in a safe place, and never commit it. If it is lost, the installations there are take no other release, and each has to be updated by hand.
- **The public key and the address** are now in `packaging/release.toml`. Commit that file.

`releases/latest/download` always leads to the newest published release. Drafts and pre-releases are not found there.

## For each version

You need GitHub's program `gh`, signed in to an account that may publish releases here.

1. Set `version` in `Cargo.toml`, commit, and push the tag:

   ```sh
   git tag v0.2.0
   git push origin main v0.2.0
   ```

2. Wait for the workflow [release.yml](../.github/workflows/release.yml). It builds Havn for Linux and Windows and puts the files into a draft release, which no installation sees. With them is `setup.sh`, which [a new server](../website/docs/install.md#set-up-a-new-server) runs to install the newest release.
3. With that version checked out, sign the draft and publish it. The note is a line on what the version brings, and admins read it before they update:

   ```sh
   cargo xtask publish --key ../havn-release.key --note "What this version brings, in a line"
   ```

   It fetches the two programs from the draft, checks that both are there and were built with the key, signs them, adds `releases.json` and `releases.json.sig`, and publishes the release. If something fails before that, the release stays a draft: run it again.

## Without GitHub

The feed can be a folder on any web server: give its address as `--feed` when you make the key. For each version, run `cargo xtask package` on each system and bring the bare programs together in `target/package`. Then sign them:

```sh
cargo xtask release --key ../havn-release.key --note "What this version brings, in a line"
```

Copy the files it names to the folder on your web server, the list and its signature last.
