#!/bin/sh
# Installs Havn on this Linux server, or updates the one that is installed.
# Run as root, beside the files it came with:
#
#   ./install.sh --url https://havn.example.com --apps apps.example.com --address 203.0.113.10
#
#   --url      where people open Havn: an https address whose name points at
#              this server. Without it Havn is opened at http://localhost:7080
#              on this server alone (through ssh, for example).
#   --apps     every app is served at <app>.<this name>. Point *.<this name>
#              at this server.
#   --address  this server's public IP address.
#
# The three are only used the first time: they go into /etc/havn/havn.toml,
# which is yours to change afterwards and never touched again.
#
# Or makes this server one of the servers of a Havn that runs on another one.
# That Havn's page Servers gives the whole command:
#
#   echo <join token> | ./install.sh --join https://havn.example.com
#
# Without the token it asks for it. It also takes it from HAVN_JOIN_TOKEN in
# the environment, or behind the address, where every user of this server can
# read it while this runs.
#
#   --name     what Havn calls this server, if not by its host name.
#
# Run again without options, it updates what is installed, Havn or agent.
#
# What it puts where: the program in /usr/local/bin/havn, the service in
# /etc/systemd/system/havn.service, the settings and the operator's token in
# /etc/havn. Havn keeps its data in /var/lib/havn. On a server that joined it
# is the program, /etc/systemd/system/havn-agent.service, and what the agent
# signs in to Havn with in /var/lib/havn-agent.
set -eu

fail() {
    echo "install.sh: $*" >&2
    exit 1
}

url='' apps='' address='' join='' token='' name=''
while [ $# -gt 0 ]; do
    case $1 in
        --join)
            [ $# -ge 2 ] || fail "--join needs Havn's address, as its page Servers gives it"
            join=$2
            shift 2
            case ${1:-} in
                '' | --*) ;;
                *) token=$1 && shift ;;
            esac
            ;;
        --url | --apps | --address | --name)
            [ $# -ge 2 ] || fail "$1 needs a value"
            case $2 in *[\"\\]*) fail "$1 cannot hold quotes or backslashes" ;; esac
            case $1 in
                --url) url=$2 ;;
                --apps) apps=$2 ;;
                --address) address=$2 ;;
                --name) name=$2 ;;
            esac
            shift 2
            ;;
        *) fail "unknown option $1 (see the top of this file)" ;;
    esac
done

here=$(cd "$(dirname "$0")" && pwd)
[ "$(id -u)" = 0 ] || fail "run it as root, for example with sudo"
[ -d /run/systemd/system ] || fail "this server does not run systemd, which starts Havn and keeps it running"
command -v docker > /dev/null || fail "Docker is not installed: see https://docs.docker.com/engine/install/"
docker info > /dev/null 2>&1 || fail "Docker does not answer: start it with 'systemctl start docker'"
[ -f "$here/havn" ] || fail "there is no havn program beside this script"
version=$("$here/havn" --version) || fail "$here/havn does not run on this server"

# ---- which of the two is it? ----
settings=/etc/havn/havn.toml
agent=/var/lib/havn-agent
service=havn
if [ -e "$settings" ] || [ -e /etc/systemd/system/havn.service ] || pgrep -f 'havn server' > /dev/null 2>&1; then
    [ -z "$join" ] || fail "Havn itself is on this server, which is one of its own servers already. It cannot be a server of another Havn too. Nothing was changed."
elif [ -n "$join" ] || [ -e "$agent/server.json" ]; then
    service=havn-agent
    [ -z "$url$apps$address" ] || fail "this server is one of the servers of another Havn, or is to be: --url, --apps and --address are for the server Havn itself runs on. Nothing was changed."
fi
[ -z "$name" ] || [ -n "$join" ] || fail "--name goes with --join"

# Before anything is installed: a token that does not work changes nothing.
if [ -n "$join" ]; then
    # Without it here, havn takes it from what is piped in, or asks.
    [ -z "$token" ] || export HAVN_JOIN_TOKEN="$token"
    "$here/havn" join "$join" --data-dir "$agent" ${name:+--name "$name"} \
        || fail "this server did not join. What is wrong is above; nothing was installed."
fi

# ---- the program ----
# Put beside the old one, then moved over it: a running Havn is not disturbed.
install -D -m 755 "$here/havn" /usr/local/bin/havn.new
# An update that Havn was in the middle of ends here: it must not take this
# program for one that failed, and put another back. Nor is the version from
# before Havn's last update of itself the one before this program.
rm -f /usr/local/bin/havn.update /usr/local/bin/havn.previous
mv -f /usr/local/bin/havn.new /usr/local/bin/havn

# ---- its settings, once ----
if [ "$service" = havn ]; then
    install -d -m 700 /etc/havn
    if [ ! -e "$settings" ]; then
        {
            echo "# Havn's settings. Restart Havn to apply a change: systemctl restart havn"
            echo "# Every setting is explained in $settings.example."
            echo 'data_dir = "/var/lib/havn"'
            [ -z "$address" ] || echo "public_address = \"$address\""
            [ -z "$apps" ] || echo "app_suffix = \"$apps\""
            [ -z "$url" ] || echo "public_url = \"$url\""
        } > "$settings"
    elif [ -n "$url$apps$address" ]; then
        echo "$settings exists: it stays as it is, and the options given here are not used."
    fi
    install -m 644 "$here/havn.example.toml" "$settings.example"
    if [ ! -e /etc/havn/havn.env ]; then
        token=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
        (umask 077 && echo "HAVN_BOOTSTRAP_TOKEN=havn_$token" > /etc/havn/havn.env)
    fi
fi

# ---- the service ----
install -m 644 "$here/$service.service" "/etc/systemd/system/$service.service"
systemctl daemon-reload
systemctl enable --quiet "$service"
echo "Starting $version ..."
# Waits until it is ready. If the first try fails systemd makes more, and
# below is the word on how they went.
systemctl restart "$service" || true

# ---- did it start? ----
log() {
    journalctl --quiet --output cat "_SYSTEMD_INVOCATION_ID=$(systemctl show --property InvocationID --value "$service")"
}
# Waits for a line that $1 describes in the log, and says $2 if none comes.
wait_for() {
    tries=0
    until log | grep -Eq "$1"; do
        tries=$((tries + 1))
        if [ "$tries" -ge 60 ]; then
            log | tail -n 20 >&2
            fail "$2 Its log is above, and goes on in: journalctl -u $service"
        fi
        sleep 1
    done
    echo
}
if [ "$service" = havn-agent ]; then
    wait_for 'linked to Havn$' "The agent is installed, but did not reach Havn within a minute. It goes on trying."
    echo "This server is connected to Havn: see its page Servers."
    exit
fi
wait_for '^(Nobody can sign in yet|Open Havn at)' "Havn did not start within a minute."
log | sed -n '/^Nobody can sign in yet/,/^  (it works once/p; /^Open Havn at/p'
if log | grep -q 'http://localhost:'; then
    echo
    echo "That address only works on this server. From your own computer, open a way there first and leave it open:"
    echo "  ssh -L 7080:127.0.0.1:7080 $(id -un)@${address:-<this server>}"
fi
if ! command -v git > /dev/null; then
    echo
    echo "git is not installed, so Havn can run images but not build them from code. To allow it, install git and run: systemctl restart havn"
fi
echo
echo "Copy Havn's key to a safe place now: without it no backup can be read."
echo "  havn key:export --config $settings"
