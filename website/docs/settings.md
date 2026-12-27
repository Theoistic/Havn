# Settings reference

What you can set about Havn on the server it runs on: every setting in the file havn.toml, and every option and variable of the program. Look here to change its address, its time zone or where it keeps its data.

Most of Havn is set in the web UI. What is here is what Havn has to know before it can show one, so it is read once, when Havn starts.

## Change a setting

[The installer](install.md) made the file `/etc/havn/havn.toml` with what you told it. It is yours: later installs do not touch it. Change it as root, then restart Havn:

```sh
sudo nano /etc/havn/havn.toml
sudo systemctl restart havn
```

Your apps' containers keep running meanwhile. Visitors who come in through Havn get no answer until it is back.

A file can look like this. No line is needed, each has a default. But leave `data_dir` as the installer wrote it: without it Havn looks for its data in another folder, and starts empty.

```toml
cluster_name = "acme-production"
public_url = "https://havn.example.com"
app_suffix = "apps.example.com"
public_address = "203.0.113.10"
time_zone = "Europe/Copenhagen"
data_dir = "/var/lib/havn"
```

`/etc/havn/havn.toml.example`, beside it, explains each setting too.

A mistake stops the start, also a setting whose name Havn does not know. The log says what is wrong:

```sh
sudo journalctl -u havn -n 20
```

## Which one wins

Some settings can also be given as an option of [`havn server`](cli.md#havn-server), or as a variable of its environment. The first of these that is there is used:

1. the option, such as `--public-url`
2. the variable, such as `HAVN_PUBLIC_URL`
3. the setting in `havn.toml`, such as `public_url`
4. the default

On a server that [the installer](install.md) set up, put variables into `/etc/havn/havn.env`, one `NAME=value` on each line, and restart Havn. Only root can read that file. Do not add options to `/etc/systemd/system/havn.service`: the installer writes that file again with each update by hand.

## Settings in havn.toml

| Setting | Default | Option and variable |
|---|---|---|
| [`public_url`](#public-url) | `http://localhost` and the port of `--listen` | `--public-url`, `HAVN_PUBLIC_URL` |
| [`app_suffix`](#app-suffix) | `localhost` | |
| [`public_address`](#public-address) | `127.0.0.1` | |
| [`cluster_name`](#cluster-name) | the server's name | |
| [`time_zone`](#time-zone) | `UTC` | |
| [`data_dir`](#data-dir) | `havn-data`, in the folder Havn is started in | `--data-dir`, `HAVN_DATA_DIR` |
| [`acme_directory`](#acme-directory) | Let's Encrypt | `--acme-directory`, `HAVN_ACME_DIRECTORY` |
| [`storage_listen`](#storage-listen) | object storage is off | `--storage-listen`, `HAVN_STORAGE_LISTEN` |
| [`storage_url`](#storage-url) | this server, on the port of `storage_listen` | `--storage-url`, `HAVN_STORAGE_URL` |
| [`update_from`](#update-from) | the address the program was built with | |

### public_url

The address people open Havn at, such as `https://havn.example.com`.

- **Passkeys** belong to its host name. It has to be a name: with an IP address nobody can sign in. Use https too, because browsers take passkeys over plain http only at `localhost`. If you change the name, nobody can sign in with the passkeys made for the old one until they [get a link](people.md#get-back-in-without-a-passkey): read [Change the address of Havn](install.md#change-the-address-of-havn) first.
- **Certificate.** If it begins with `https://` and the proxy runs (`--proxy`), Havn answers at this name on port 443 and gets the certificate by itself. The name has to have a dot in it and lead to this server, and must not be a domain of an app: Havn does not start then. See [Certificates](https.md).
- **Git.** Code is pushed to `<public_url>/git/<app>.git`.
- **Other servers** join at this address, and only over https.

Refused when it does not begin with `http://` or `https://`, also as the option or the variable.

If you left it out and Havn listens on one address of this server that is not `127.0.0.1`, the default is `http://` with that address. Passkeys do not work there, so set it.

### app_suffix

What the address of every app ends in. With `apps.example.com`, the app `shop` is at `shop.apps.example.com`. Point a wildcard DNS record, `*.apps.example.com`, at the server. See [Domains](domains.md).

Refused when it is not a domain name in lower case.

### public_address

The address that domains have to point to: the server's public IP address, or a name that leads to it. The **Domains** page of each app shows it to whoever sets up DNS, and Havn compares with it before it asks for a certificate.

Give the IPv4 address here. Havn finds out by itself which IPv6 addresses are the server's, and they count too. They do not if the proxy listens over IPv4 only ([`--proxy-http`](#options-of-havn-server)).

Refused with `https://` in front of it, or with a space in it.

### cluster_name

What this Havn is called, from 1 to 60 characters. The sign-in page and every other page show it, so that you can tell two of them apart.

The default is the server's own name. A Havn that calls itself `local` already stays that until you set this.

### time_zone

The zone that freeze windows, the schedules of jobs and the nightly work are read in, as a name such as `Europe/Copenhagen` or `America/New_York`. Refused when Havn does not know the name.

### data_dir

The folder where Havn keeps everything it knows, its key and the code that was pushed to it. It is made if it is missing. What is in it is on [What Havn keeps on disk](data-directory.md).

> [!WARNING]
> Changing this moves nothing. Havn starts empty in the new folder, as if it had just been installed. Stop Havn and move the old folder there first.

Refused while another Havn runs on the same folder.

### acme_directory

Where Havn asks for certificates, as the address of an ACME directory. While you try things out, use Let's Encrypt's staging server. It has far higher limits, but browsers do not trust its certificates:

```toml
acme_directory = "https://acme-staging-v02.api.letsencrypt.org/directory"
```

Another ACME server works if this server trusts the certificate it shows. Refused when it is not an http or https address.

### storage_listen

The address and port where [object storage](object-storage.md) answers, such as `0.0.0.0:7090`. Setting it turns object storage on. So does `--storage`, which uses `127.0.0.1:7090` when no address is given.

Refused when it is not an IP address with a port.

### storage_url

The address that S3 clients and linked apps are told, such as `https://s3.example.com`. An https address is served by the proxy, with a certificate, as [`public_url`](#public-url) is.

Set it before you link an app. An app in a container cannot use the default when that is `http://localhost:7090`, because there `localhost` is the container itself.

Refused with a path behind the host.

### update_from

Another folder on a web server where Havn looks for [new versions of itself](updates.md), such as a copy of your own. The versions there have to be signed with the key this program was built with. A program that was built without a key looks for none, whatever is set here.

Refused when it is not an http or https address.

## Options of havn server

The installer's service starts Havn with:

```sh
havn server --config /etc/havn/havn.toml --proxy
```

| Option | Variable | Default | What it is |
|---|---|---|---|
| `--config` | `HAVN_CONFIG` | `./havn.toml`, if there is one | The settings file. One that you name has to exist. |
| `--data-dir` | `HAVN_DATA_DIR` | | Wins over [`data_dir`](#data-dir). |
| `--listen` | `HAVN_LISTEN` | `127.0.0.1:7080` | Where the web UI and the API answer. The default can only be reached on the server itself, and through the proxy when `public_url` is an https address. This port has no encryption: do not open it to the internet. |
| `--public-url` | `HAVN_PUBLIC_URL` | | Wins over [`public_url`](#public-url). |
| `--bootstrap-token` | `HAVN_BOOTSTRAP_TOKEN` | a new one at each start, which Havn prints | The [operator's token](tokens.md#use-the-operators-token). It may do everything, and nothing it asks for waits for a person. The installer put one into `havn.env`. It has at least 16 characters, or Havn does not start. An empty one counts as not set. |
| `--node-name` | `HAVN_NODE_NAME` | the server's name | What this server is called in Havn. You can change it later. A name of another server is refused. |
| `--alert-webhook` | `HAVN_ALERT_WEBHOOK` | | Where [alerts](alert-channels.md) are posted as JSON. While it is set, the address of the channel **Webhook** cannot be changed in the web UI. |

The server's name is what the variable `HOSTNAME` says, or `COMPUTERNAME` on Windows, and otherwise what the system calls the server. A server that Havn already calls `local` stays that, because its containers, databases and volumes are on record under this name. For another name set `HAVN_NODE_NAME` in `havn.env`: they go along with it.

### Apps and certificates

| Option | Variable | Default | What it is |
|---|---|---|---|
| `--proxy` | `HAVN_PROXY` | off | Runs the reverse proxy: the part that takes visitors to your apps. Without it no app can be reached through Havn, no certificates are asked for, and a deploy does not move visitors step by step. |
| `--proxy-http` | `HAVN_PROXY_HTTP` | `[::]:80` | Where the proxy listens for http. Let's Encrypt has to reach it on port 80. `[::]` is every address of the server, over IPv6 and IPv4; on a server without IPv6 it is the same as `0.0.0.0`. With `0.0.0.0:80` the proxy answers over IPv4 only: make no AAAA records then. |
| `--proxy-https` | `HAVN_PROXY_HTTPS` | `[::]:443` | Where the proxy listens for https, in the same way. |
| `--acme-directory` | `HAVN_ACME_DIRECTORY` | | Wins over [`acme_directory`](#acme-directory). |

### Buckets

| Option | Variable | Default | What it is |
|---|---|---|---|
| `--storage` | `HAVN_STORAGE` | off | Turns [object storage](object-storage.md) on. |
| `--storage-listen` | `HAVN_STORAGE_LISTEN` | `127.0.0.1:7090` | Wins over [`storage_listen`](#storage-listen), and turns object storage on too. |
| `--storage-url` | `HAVN_STORAGE_URL` | | Wins over [`storage_url`](#storage-url). |

`HAVN_PROXY` and `HAVN_STORAGE` are on with `true`, `yes`, `on` or `1`, and off with `false`, `no`, `off`, `0` or nothing. Capitals make no difference. With any other word Havn does not start.

### The container engine

| Option | Variable | Default | What it is |
|---|---|---|---|
| `--runtime` | `HAVN_RUNTIME` | `docker` | What runs the containers. The other choice is `mock`, which needs no Docker: containers are only pretended, to [look around](try-havn.md). |
| `--engine` | `HAVN_ENGINE` | the one the `docker` command uses | Where Docker answers, such as `unix:///var/run/docker.sock`, or `npipe:////./pipe/docker_engine` on Windows. |

Two Havns can share one Docker, for example one to try things in. Each leaves the containers of the other alone. Give the second a data folder and ports of its own, and its databases names that the first does not use.

### Only for working on Havn

Do not use these on a server that others can reach.

| Option | What it does |
|---|---|
| `--dev` | Gives containers one second to stop, whatever the app's own setting is. |
| `--no-passkey` | Prints an address that signs a browser in without a passkey. Needs `--dev`, and is refused unless `--listen` is an address of this computer alone. |
| `--dev-upstream` | Sends the requests for every app to one address, and skips the HTTP health checks. Needs `--dev`. |

They have no variables.

## Options of havn agent

The agent runs on each [server that joined](servers.md), and has no settings file. Its service starts it with `--data-dir /var/lib/havn-agent`.

| Option | Variable | Default | What it is |
|---|---|---|---|
| `--data-dir` | `HAVN_DATA_DIR` | `havn-agent`, in the folder it is started in | Where the agent keeps what it signs in to Havn with. `havn join` made it. |
| `--runtime` | `HAVN_RUNTIME` | `docker` | The same as Havn itself was started with. |
| `--engine` | `HAVN_ENGINE` | the one the `docker` command uses | Where Docker answers on that server. |

The variables of the other commands, such as `HAVN_URL` and `HAVN_TOKEN`, are on the [Command line reference](cli.md#connect). `havn server` does not use them.
