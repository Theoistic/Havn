# Making a release

Havn updates itself from the releases of this repository on GitHub. Once a day an installation looks at the newest one, and an admin installs it with a button or with `havn update`. What an admin sees is in [Update Havn](../website/docs/updates.md).

A release is signed on your own computer, with a key that GitHub never has. An installation takes nothing that is not signed with it, so whoever gets into the repository or its workflows cannot send a program of their own to every server.

## The release key

The releases here are signed with one key, which was made once:

- **The private key** is not in the repository. Keep it outside, with a copy in a safe place, and never commit it. The commands below expect it in `../havn-release.key`.
- **The public key and the address of the releases** are in `packaging/release.toml` and are built into every Havn.

Do not make another key for this repository. The installations there are take only what is signed with this one, so after a change each has to be updated by hand.

A fork that publishes its own releases needs a key of its own. Set `public_key` and `feed` in `packaging/release.toml` to `""`, run this with your repository in the address, and commit the file:

```sh
cargo xtask release-key ../havn-release.key --feed https://github.com/<owner>/<repository>/releases/latest/download
```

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
