#!/bin/sh
# Makes a new Ubuntu or Debian server into one that runs Havn: installs Docker
# and git, fetches the newest release of Havn, and runs its install.sh. Run as
# root, or given to a cloud provider as what a new server does first:
#
#   #!/bin/sh
#   curl -fsSL https://github.com/Theoistic/Havn/releases/latest/download/setup.sh |
#       sh -s -- --url https://havn.example.com --apps apps.example.com
#
# The options are those of install.sh. --address may be left out where the
# server has its public address itself, as at most providers. Give no secrets
# here: containers can read what a provider was given for a server.
set -eu

releases=https://github.com/Theoistic/Havn/releases

fail() {
    echo "setup.sh: $*" >&2
    exit 1
}

# A server that has just started may still be updating itself.
apt() {
    DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 -qq "$@"
}

# From Docker's own packages, as https://docs.docker.com/engine/install/ says.
install_docker() {
    install -d -m 755 /etc/apt/keyrings
    curl -fsSL "https://download.docker.com/linux/$ID/gpg" -o /etc/apt/keyrings/docker.asc
    chmod a+r /etc/apt/keyrings/docker.asc
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/$ID $VERSION_CODENAME stable" \
        > /etc/apt/sources.list.d/docker.list
    apt update
    apt install docker-ce docker-ce-cli containerd.io docker-buildx-plugin
}

# The address this server reaches the internet from, if it is a public one.
public_address() {
    address=$(ip -4 route get 1.1.1.1 | sed -n 's/.* src \([0-9.]*\).*/\1/p')
    case $address in
        '' | 10.* | 192.168.* | 172.1[6-9].* | 172.2[0-9].* | 172.3[01].* | 100.6[4-9].* | 100.[7-9][0-9].* | 100.1[01][0-9].* | 100.12[0-7].*)
            fail "this server does not know its public address: give it with --address"
            ;;
    esac
    echo "$address"
}

# All of it is read before any of it runs, so that a download that breaks off
# does nothing.
main() {
    [ "$(id -u)" = 0 ] || fail "run it as root"
    . /etc/os-release
    case $ID in
        ubuntu | debian) ;;
        *) fail "this is made for Ubuntu and Debian, not $ID. Install Docker and git yourself, and run install.sh from $releases" ;;
    esac
    [ "$(uname -m)" = x86_64 ] || fail "Havn is only published for x86_64, and this server is $(uname -m)"

    # Without a domain Havn is opened through ssh, and needs no address.
    case " $* " in
        *" --address "*) ;;
        *" --url "*)
            address=$(public_address)
            set -- "$@" --address "$address"
            ;;
    esac

    # GitHub leads from "latest" to the newest tag, v0.1.0.
    newest=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$releases/latest")
    version=${newest##*/v}
    [ "$version" != "$newest" ] || fail "there is no release of Havn at $releases"
    name=havn-$version-linux-x86_64

    folder=$(mktemp -d)
    trap 'rm -rf "$folder"' EXIT
    echo "Fetching Havn $version ..."
    curl -fsSL "$releases/download/v$version/$name.tar.gz" -o "$folder/havn.tar.gz"
    tar -xzf "$folder/havn.tar.gz" -C "$folder"

    echo "Installing Docker and git ..."
    apt update
    apt install ca-certificates curl git
    command -v docker > /dev/null || install_docker

    # What is piped in is this script, not for install.sh to read.
    "$folder/$name/install.sh" "$@" < /dev/null
}

main "$@"
