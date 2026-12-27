# Deploy from a Git repository

Build from a repository on GitHub, GitLab or elsewhere, by hand, when its branch changes, or when it calls a hook.

The repository needs a [Dockerfile](builds.md), and the server needs `git`. If `git` was missing when Havn started, install it and restart Havn.

## Connect the repository

1. Open the app and go to the tab **Deploy** ([in the demo](demo:/apps/shop/deploy)).
2. Press **Change** and choose **Git repository**.
3. Fill in **Repository** with its HTTPS address, such as `https://github.com/acme/shop`, and **Branch or tag**. Leave **Dockerfile** and **Build folder** as they are if the Dockerfile is at the top of the repository.
4. Press **Save**. For a private repository, [give a token](#use-a-private-repository) now.
5. Press **Deploy now**.

Or save the same and deploy at once:

```sh
havn deploy shop --git https://github.com/acme/shop --branch main --wait
```

Every deploy builds the newest commit of the branch at that moment. SSH addresses, such as `git@github.com:acme/shop.git`, do not work.

## Use a private repository

1. At GitHub, GitLab or wherever the repository is, create an access token that can read it, and nothing more.
2. On the **Deploy** tab, under **Private repository**, press **Give a token**.
3. Paste it into **Access token** and press **Keep the token**.

Bitbucket and some others want a user name as well. Type both, as `user:token`.

Havn keeps the token encrypted and never shows it again. **Replace** changes it and **Forget it** removes it. If you move the app to a repository on another host, the token is removed too, so that the new host never sees it.

Only a person can give the token, in the web UI. The command line and Havn's own tokens cannot.

## Deploy each new commit

You have to do nothing for this: Havn looks at the branch every minute and deploys a new commit by itself. To stop that, press **Change**, switch off **Deploy when the branch changes** and press **Save**. This switch is only in the web UI.

- Connecting a repository deploys nothing. The next new commit does.
- If you switch it on again later, a commit that arrived in the meantime is deployed within a minute.
- A commit that arrives during a deploy waits for its turn. A newer one takes its place.
- **Last looked** on the **Deploy** tab shows the commit Havn saw, or why it could not read the repository.
- A commit that arrives in a [freeze window](rules.md#stop-deploys-for-a-while) is deployed when the window ends, or the newest one if there are several.
- If the deploy of a commit is refused for another reason, the **Deploy** tab says why. Havn does not try that commit again. Press **Deploy now** when the reason is gone, or wait for the next commit.

If your tests run in CI, switch this off and let [CI start the deploy](ci.md). Otherwise a commit goes live before its tests have passed.

## Deploy when something calls a hook

A deploy hook is a secret address. A `POST` to it starts a deploy, without signing in. Use it to deploy at once instead of within a minute, or where you cannot run the `havn` program. It works for an app that deploys an image or pushed code too.

On the **Deploy** tab, under **Deploy hook**, press **Make a deploy hook** and copy the address. It is shown only once:

```text
https://havn.example.com/api/hooks/deploy/<secret>
```

Whoever knows the address can deploy the app, but nothing else. If it leaks, press **Make a new address**, and the old one stops working. **Remove** switches the hook off.

### Let GitHub, GitLab or Gitea call it

In the settings of the repository, add a webhook:

- **Address:** the address of the hook
- **Content type:** `application/json`. GitHub's other one, a form, works too
- **Events:** only pushes

A push of the app's branch starts a deploy. A push of another branch is answered and ignored, unless the app deploys an image: then every push starts a deploy. A push that does not say which branch it is of is refused. The host of the repository has to reach your Havn over the network.

[Deploy from CI](ci.md#call-the-deploy-hook) shows how to call the hook yourself, and what it answers.

## When the repository cannot be read

The deploy fails in the step **Build the image**, and what was live goes on running.

| What Havn says | What to do |
|---|---|
| It asked for a token: it is private, or does not exist | Check the address, then give a token. |
| It refused the token | The token has expired, or may not read this repository. Give a new one with **Replace**. |
| It was not found | Check the address. Some hosts also say this when the token may not read the repository. |
| It has no branch or tag called `main` | Correct **Branch or tag**. |

Havn waits 15 seconds for the host to say which commit is the newest. It then fetches that one commit by its id. GitHub and GitLab allow that. A Git server that does not allow it cannot be used.
