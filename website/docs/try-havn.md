# Try Havn on your own computer

See Havn work before you give it a server. There are three ways: in your browser, with made-up containers, or with Docker.

| | You need | What is real |
|---|---|---|
| [In the browser](#look-around-in-the-browser) | Nothing | Only the web UI |
| [With made-up containers](#run-it-with-made-up-containers) | [The program](#get-the-program) | Havn itself, but no container runs |
| [With Docker](#run-it-with-docker) | [The program](#get-the-program) and Docker | Everything, except certificates and visitors from outside |

## Look around in the browser

The [demo](demo:/) is the web UI of Havn on a simulated cluster. Look at [an app](demo:/apps/shop), [how it is deployed](demo:/apps/shop/deploy) or [the databases](demo:/databases). You can press every button: nothing leaves your browser, and nothing is kept when you reload the page.

The button **Demo** in the corner belongs to the simulation, not to Havn. With it you can:

- let time run 10 or 60 times as fast, or stop it;
- make something happen, such as **tor-2 stops reporting** or **Next deploy fails its health check**;
- start over, **With the seeded cluster** or **As a first run**, which shows a Havn with nothing in it yet.

The demo also shows a few things that a real Havn does not do, such as deploying compose files. [What Havn does not do](limits.md) names them.

A Havn of your own has the same simulation: add `?demo` to its address, as in `https://havn.example.com/?demo`.

## Get the program

Download it from [Havn's releases](https://github.com/Theoistic/Havn/releases): `havn-<version>-linux-x86_64`, or `havn-<version>-windows-x86_64.exe` for Windows. It is one file and needs no other. The commands below call it `havn`; on Linux, make it executable with `chmod +x` first.

Or build it from [its source on GitHub](https://github.com/Theoistic/Havn). You need [Rust](https://rustup.rs):

```sh
apt install build-essential git pkg-config libssl-dev  # on Debian and Ubuntu, as root
git clone https://github.com/Theoistic/Havn.git
cd Havn
cargo xtask dist
```

On another Linux, install a C compiler, `git`, `pkg-config` and OpenSSL's headers in place of the first line.

The result is one file, `target/release/havn`, or `target\release\havn.exe` on Windows. Write the whole path if it is not on your `PATH`.

## Run it with made-up containers

```sh
havn server --runtime mock --dev
```

This is Havn itself, and only the containers are made up. Deploys go through all their steps, but no image is pulled, nothing is built, and there is no app to open. `--dev` gives a container one second to stop, in place of the usual 30.

### Sign in

1. The server prints a link that begins with `http://localhost:7080/#link=`. Open it within an hour. It works once.
2. Type your name, your email and a name for the passkey, such as the device it is on. Press **Make my passkey**. A passkey takes the place of a password: your browser asks for your fingerprint, your face, your PIN or a security key.
3. You are signed in. From now on, open `http://localhost:7080`.

Use the name `localhost`, not `127.0.0.1`: passkeys only work with a name.

If your computer cannot make a passkey, start the server with both `--dev` and `--no-passkey`. It then prints an address that signs the browser in without one, as "Developer". That is refused unless Havn listens on this computer alone, which it does by default.

## Run it with Docker

Start Docker, or Docker Desktop on Windows and macOS. Then:

```sh
havn server --proxy --proxy-http 127.0.0.1:8080 --proxy-https 127.0.0.1:8443
```

[Sign in](#sign-in) as above, and go on with [your first app](first-app.md). All of it works here. To build your own code, Havn needs `git` on this computer.

`--proxy` starts the part of Havn that leads visitors to the apps. An app called `shop` is then at `http://shop.localhost:8080`. Chrome, Edge and Firefox take every name that ends in `.localhost` for this computer. For another browser or tool you may have to add the name to the `hosts` file.

The two addresses keep the apps on this computer. Without them the proxy listens on ports 80 and 443 for every computer in your network, and on Linux it may only do so as root. There are no certificates here, because Let's Encrypt cannot reach your computer.

Havn finds Docker where the `docker` command does: at `DOCKER_HOST`, in the Docker context you chose, or at Docker's usual place. If yours is somewhere else, as rootless Docker may be, give its address with `--engine`, for example `--engine unix:///run/user/1000/docker.sock`.

That Docker has to run on the same computer as Havn, and Havn itself not in a container: it reaches the web containers at `127.0.0.1`. With the Docker of another machine, health checks get no answer and deploys fail. To use another machine, [add it as a server](servers.md).

This was tried on Linux and with Docker Desktop on Windows, but not on macOS, and not with Windows containers.

## Use the command line

The server also prints a token, which begins with `havn_`, for the command line. In a second terminal:

```sh
export HAVN_TOKEN=havn_...    # PowerShell: $env:HAVN_TOKEN = "havn_..."
havn apps:list
```

The token is a new one each time the server starts. To keep one, set `HAVN_BOOTSTRAP_TOKEN` to a secret of your own with at least 16 characters before you start the server. [The command line](cli.md) lists every command.

## Stop, go on, and start over

Press Ctrl+C to stop the server. Real containers go on running without it, but nobody reaches the apps until it runs again. Havn keeps what it knows in the folder `havn-data`, in the folder where you started it. Start it there again and everything is as you left it.

To remove everything after a try with Docker:

1. Delete your apps and databases in Havn. That removes their containers and their data.
2. Stop the server.
3. Delete the folder `havn-data`.

If you delete the folder first, the containers and Docker volumes stay behind, and you have to remove them with `docker`. In either case the images stay in Docker, and so does what it keeps of builds. The names of the images that Havn built begin with `registry.havn.internal/`.

## Run two at once

You can have two Havns on one computer, for example one for each project. Each needs its own folder (`--data-dir`) and its own ports (`--listen`, `--proxy-http`, `--proxy-https`). They leave each other's containers alone. Only the names of databases have to differ.
