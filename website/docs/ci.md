# Deploy from CI

Let your CI deploy with a token of its own, and fail when the deploy fails. With complete examples for GitHub Actions and GitLab CI.

There are three ways:

| Way | The job fails when the deploy fails | Needs |
|---|---|---|
| [Build an image in CI](#build-an-image-and-deploy-it), then run `havn deploy --wait` | Yes | A registry, a token, the `havn` program |
| [Push the code](#push-the-code-to-havn) with `git push` | No, only when the push fails | A token |
| [Call the deploy hook](#call-the-deploy-hook) with `curl` | No, only when the deploy cannot start | The secret address of the hook |

The first is the best choice for most: the image that you tested is the one that runs.

## Make a token for CI

1. Open **Admin > Tokens** ([in the demo](demo:/admin/tokens)) and press **Create a token**.
2. Give it a name such as `ci-shop`, choose **CI** under **For**, and **Deploy to chosen apps** under **May**, with only this app.
3. Choose when it expires, and press **Create token**.
4. Copy the token. It is shown only once.
5. Store it in your CI as a secret variable with the name `HAVN_TOKEN`.

This token can deploy the app and read its logs. It cannot roll back, approve a deploy, or deploy in a [freeze window](rules.md#stop-deploys-for-a-while). [Tokens](tokens.md) has the details.

## Get the havn program into the job

The `havn` program on your server, `/usr/local/bin/havn`, is also the command line. It is one file for Linux. Put a copy where your jobs can get it, such as on a web server of yours or in the image your runner uses. The examples below download it from `https://files.example.com/havn`: put your own address there. After an [update](updates.md) of Havn, replace the copy too.

It needs the same kind of processor as your server, and a Linux that is not older than the one it was [built on](install.md#build-the-archive). If a job says `GLIBC_… not found`, use a newer image for it. Alpine does not work.

The program reads two variables: `HAVN_URL`, the address of your Havn, and `HAVN_TOKEN`.

## Build an image and deploy it

If the registry is private, [give Havn an account for it](images.md#use-a-private-registry) first.

### GitHub Actions

Save the token under **Settings > Secrets and variables > Actions**. Then add `.github/workflows/deploy.yml`:

```yaml
name: Deploy
on:
  push:
    branches: [main]

jobs:
  deploy:
    runs-on: ubuntu-24.04
    timeout-minutes: 45
    permissions:
      contents: read
      packages: write
    steps:
      - uses: actions/checkout@v4
      - name: Build and push the image
        env:
          REGISTRY_TOKEN: ${{ secrets.GITHUB_TOKEN }}
        run: |
          echo "$REGISTRY_TOKEN" | docker login ghcr.io --username "$GITHUB_ACTOR" --password-stdin
          docker build --tag "ghcr.io/acme/shop:$GITHUB_SHA" .
          docker push "ghcr.io/acme/shop:$GITHUB_SHA"
      - name: Deploy
        env:
          HAVN_URL: https://havn.example.com
          HAVN_TOKEN: ${{ secrets.HAVN_TOKEN }}
        run: |
          curl --fail --silent --show-error --location --output havn https://files.example.com/havn
          chmod +x havn
          ./havn deploy shop --image "ghcr.io/acme/shop:$GITHUB_SHA" --wait
```

> [!NOTE]
> `GITHUB_TOKEN` is a secret that GitHub makes for every job, so you do not have to add it.

### GitLab CI

Save the token under **Settings > CI/CD > Variables**, masked and protected. Then add `.gitlab-ci.yml`:

```yaml
stages: [build, deploy]

variables:
  IMAGE: $CI_REGISTRY_IMAGE:$CI_COMMIT_SHA

build:
  stage: build
  image: docker:28
  services: ["docker:28-dind"]
  rules:
    - if: $CI_COMMIT_BRANCH == "main"
  script:
    - echo "$CI_REGISTRY_PASSWORD" | docker login "$CI_REGISTRY" --username "$CI_REGISTRY_USER" --password-stdin
    - docker build --tag "$IMAGE" .
    - docker push "$IMAGE"

deploy:
  stage: deploy
  image: debian:12-slim
  timeout: 45 minutes
  rules:
    - if: $CI_COMMIT_BRANCH == "main"
  variables:
    HAVN_URL: https://havn.example.com
  script:
    - apt-get update && apt-get install --yes ca-certificates curl
    - curl --fail --silent --show-error --location --output /usr/local/bin/havn https://files.example.com/havn
    - chmod +x /usr/local/bin/havn
    - havn deploy shop --image "$IMAGE" --wait
```

### What --wait does

It prints the log of the deploy and ends with an error unless the new release went live. That includes a deploy that was cancelled, denied, or replaced by a newer one.

- If the job is stopped, or runs out of time, the deploy goes on.
- If a [second admin](rules.md#have-a-second-admin-approve-each-deploy) has to approve, the command waits until somebody does. Give the job a time limit.
- If Havn restarts meanwhile, the command goes on when it is back. After 2 minutes without an answer it gives up with an error, and the deploy may still be running.

### Let Havn build instead

Without a registry, Havn can build the code itself. First [connect the repository](git-repositories.md) in the web UI, and switch off **Deploy when the branch changes**. Then leave out the steps that build an image, and replace the last command with this:

```sh
havn deploy shop --git https://github.com/acme/shop --branch main --wait
```

This builds the newest commit of the branch at that moment. If somebody has pushed again since the job began, that is a later commit than the one you tested.

The address has to be the one you connected. A token that may only deploy cannot change it: with another address the command is refused with `Outside what its token allows`.

## Push the code to Havn

This needs no `havn` program and no registry. The job must fetch the whole history: a push from a copy that has only the newest commits fails.

For GitHub Actions:

```yaml
name: Deploy
on:
  push:
    branches: [main]

jobs:
  deploy:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - name: Push to Havn
        env:
          HAVN_TOKEN: ${{ secrets.HAVN_TOKEN }}
        run: git push "https://ci:$HAVN_TOKEN@havn.example.com/git/shop.git" HEAD:refs/heads/main
```

For GitLab CI:

```yaml
deploy:
  image:
    name: alpine/git
    entrypoint: [""]
  variables:
    GIT_DEPTH: "0"
  rules:
    - if: $CI_COMMIT_BRANCH == "main"
  script:
    - git push "https://ci:$HAVN_TOKEN@havn.example.com/git/shop.git" HEAD:refs/heads/main
```

The job's log shows the build and the deploy. The job succeeds once Havn has the code, also if the deploy then fails. [Push code to Havn](git-push.md) has more.

## Call the deploy hook

A deploy hook is a secret address that starts a deploy of the app as it is set up. Make one [on the Deploy tab](git-repositories.md#deploy-when-something-calls-a-hook), store it as the secret `HAVN_DEPLOY_HOOK`, and call it as the last step of a job:

```sh
curl --fail-with-body --request POST "$HAVN_DEPLOY_HOOK"
```

In GitHub Actions:

```yaml
      - name: Deploy
        env:
          HAVN_DEPLOY_HOOK: ${{ secrets.HAVN_DEPLOY_HOOK }}
        run: curl --fail-with-body --request POST "$HAVN_DEPLOY_HOOK"
```

In GitLab CI:

```yaml
deploy:
  image:
    name: curlimages/curl
    entrypoint: [""]
  rules:
    - if: $CI_COMMIT_BRANCH == "main"
  script:
    - curl --fail-with-body --request POST "$HAVN_DEPLOY_HOOK"
```

The request needs no body and no other sign-in. You cannot say which image to deploy: Havn uses the one under **Where the code comes from**. So let CI push a tag that moves, such as `ghcr.io/acme/shop:main`, and set that as the image. Havn pulls it anew each time.

| Status | Meaning |
|---|---|
| 202 | The deploy has started, and the answer has its number: `{"Ok":{"note":"Deploy 12 of shop started.","deploy":12}}`. A push webhook for a branch that the app does not deploy gets 202 too, and starts nothing. |
| 404 | There is no hook at this address. It was removed or replaced. |
| 409 | The deploy was refused, during a freeze window for example. `message` says why. |

The answer comes when the deploy starts, not when it ends. If it fails later, the alert **Deploy failed** tells you.

## When the job fails before the deploy starts

- **No token was given:** `HAVN_TOKEN` is empty in this job. Secrets are often not given to jobs for forks or for branches that are not protected.
- **Havn cannot be reached:** the runner has to reach the address of your Havn. If that is open only in your own network, use a runner inside it.
- **The deploy is refused:** a [rule](rules.md) or a freeze window forbids it. The message says which.
