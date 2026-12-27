# Push code to Havn

Deploy with git push: every app has a Git repository on your server. What you push is built and goes live, and your terminal shows how that goes.

Your repository needs a [Dockerfile](builds.md), and the server needs `git`. If you want your code to stay on GitHub or GitLab only, [deploy from there](git-repositories.md) instead.

## Push for the first time

1. [Create the app](apps.md#create-an-app). A new app is set up for pushes of the branch `main`.
2. Under **Admin > Tokens**, [create a token](tokens.md#create-a-token). For **May**, choose **Deploy to chosen apps**, and then this app. The token is your password for Git.
3. In your repository, add Havn as a remote and push. The app's tab **Deploy** ([in the demo](demo:/apps/booking-api/deploy)) shows these commands with your own address:

```sh
git remote add havn https://shop@havn.example.com/git/shop.git
git push havn main
```

When Git asks for a password, paste the token. A credential helper, which most Git installations have, keeps it for the next time. The user name in the address, here `shop`, can be anything. With the name of the app there, Git keeps one token for each app. Pushing over SSH is not possible.

If your own branch has another name, say which one becomes `main` on Havn:

```sh
git push havn my-branch:main
```

> [!WARNING]
> Use an `https://` address. Over plain `http://`, anybody on the way can read the token.

## What you see

Git shows the build and the deploy, each line after the word `remote:`.

```text
remote: Deploying main at 4f2c1a9 as deploy 1.
remote: It goes on if you leave. Watch it at https://havn.example.com/apps/shop/deploys/1
...
remote: Building commit 4f2c1a9 of main from Dockerfile.
...
remote: v1 is live.
remote: shop is at https://shop.apps.example.com
```

Ctrl+C stops the output, not the deploy. To stop the deploy, [cancel it](deploys.md#cancel-a-deploy).

> [!NOTE]
> `git push` succeeds as soon as Havn has your code, even if the build or the deploy then fails. In a script or in CI, use [a command that fails with the deploy](ci.md#what-wait-does).

## Deploy the same commit again

Git has nothing to send if you push a commit twice, so nothing happens. Press **Deploy now** on the **Deploy** tab instead, or:

```sh
havn deploy shop --push --wait
```

Both build the newest commit that was pushed.

## Choose the branch, Dockerfile or folder

On the **Deploy** tab, press **Change**, edit the fields and press **Save**. Or let the command line change them and deploy at once:

```sh
havn deploy shop --push --branch release --dockerfile docker/Dockerfile --context web
```

Pushes of other branches are accepted and kept, but not deployed. Tags are not deployed either. [How code is built](builds.md) explains the Dockerfile and the folder.

If the app was deployed from an image or another repository before, choose **Push to Havn** there first. Until then, Havn keeps what you push and deploys nothing.

## Get the code back out

The same address and token work for `git clone` and `git fetch`:

```sh
git clone https://shop@havn.example.com/git/shop.git
```

Do not make this your only copy. Deleting the app deletes its repository, and [backups of Havn](backup-havn.md) do not contain pushed code. After a restore, push each app once more.

## When a push does not deploy

| Git says | What to do |
|---|---|
| Authentication failed | The token is wrong, expired or revoked. If Git does not ask for a new one, delete the old one from your credential helper. |
| `Outside what its token allows: …`, or `… may only read` | Use a token that may deploy this app. |
| `There is no app called …` | Create the app first. |
| `… is kept and not deployed: shop deploys main` | You pushed another branch than the one that is deployed. |
| `Kept and not deployed: the source of shop is …` | Choose **Push to Havn** as the source. |
| `Not deployed: …` | The deploy was refused, during a [freeze window](rules.md#stop-deploys-for-a-while) for example. Your commit is kept, and **Deploy now** deploys it later. |
| `Another push to shop is still arriving` | Wait until it is done and push again. |
| `git is not installed on its server` | Install `git` on the server and restart Havn. |
| `shallow update not allowed`, or `fetch first` when nobody else pushed | Your copy has only the newest commits. Get the rest with `git fetch --unshallow`. |
| `non-fast-forward` | You changed commits that you had pushed. `git push --force havn main` puts yours in their place and deploys them. |

If a [second admin](rules.md#have-a-second-admin-approve-each-deploy) has to approve the deploy, the push ends and the deploy waits for that.

A push can hold up to 2 GiB and take up to an hour. One that breaks off changes nothing. If the token expires or is revoked while a push arrives, the code is kept and not deployed.
