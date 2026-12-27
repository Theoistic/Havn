//! The command line, declared with clap. No behaviour lives here.

use std::net::SocketAddr;
use std::num::ParseIntError;
use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand};
use havn_ui_contract::data::alerts::channels::{ChannelKind, Security};
use havn_ui_contract::data::config::{DNS_PROVIDERS, HAVN};

#[derive(Parser)]
#[command(name = "havn", version, about = "Havn: a self-hosted PaaS")]
pub struct Cli {
    #[command(flatten)]
    pub connection: Connection,
    #[command(subcommand)]
    pub command: Command,
}

/// How client commands reach a Havn server. Given before the command, or
/// more usually through the environment.
#[derive(Args)]
pub struct Connection {
    /// The Havn server to talk to.
    #[arg(long, env = "HAVN_URL", default_value = "http://127.0.0.1:7080")]
    pub url: String,

    /// The API token to authenticate with.
    #[arg(long, env = "HAVN_TOKEN", hide_env_values = true)]
    pub token: Option<String>,

    /// Why this is asked for. The person who decides on a command that waits
    /// for approval reads it.
    #[arg(long, env = "HAVN_REASON", global = true)]
    pub reason: Option<String>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the control plane, with an agent for this host in the same process.
    Server(Box<ServerArgs>),
    /// Add this server to a Havn that runs on another one. Its page Servers
    /// gives the whole command. Then run `havn agent` here.
    Join(JoinArgs),
    /// Run the agent of a server that joined. It connects to Havn, which
    /// reaches this server's container engine and apps over that connection.
    Agent(AgentArgs),
    /// Bring an installation back from a backup of Havn's own data, into an
    /// empty data directory. Run it on the new server before Havn is
    /// installed there: the installer starts Havn, and nothing is restored
    /// over one that was started. The restored Havn holds back until
    /// `havn backup:take-over`.
    Restore(RestoreArgs),
    /// Print the encryption key file, to store a copy away from this server:
    /// `havn key:export > havn-recovery-key.txt`.
    #[command(name = "key:export")]
    KeyExport(Installation),
    #[command(flatten)]
    Client(ClientCommand),
}

#[derive(Args)]
pub struct JoinArgs {
    /// Where Havn answers, such as https://havn.example.com.
    pub address: String,

    /// The join token. It works once, for a day. Left out, it is read from
    /// the standard input: every user of this server can read an argument.
    #[arg(env = "HAVN_JOIN_TOKEN", hide_env_values = true)]
    pub token: Option<String>,

    /// What Havn calls this server. Defaults to its host name.
    #[arg(long)]
    pub name: Option<String>,

    #[command(flatten)]
    pub folder: AgentFolder,
}

#[derive(Args)]
pub struct AgentArgs {
    #[command(flatten)]
    pub folder: AgentFolder,

    /// The container runtime backend that Havn uses for this server. It is
    /// the one Havn itself was started with.
    #[arg(long, env = "HAVN_RUNTIME", default_value = "docker")]
    pub runtime: String,

    /// The engine's socket, named pipe or URL. Defaults to the backend's own default.
    #[arg(long, env = "HAVN_ENGINE")]
    pub engine: Option<String>,
}

/// Where the agent keeps what it signs in to Havn with.
#[derive(Args)]
pub struct AgentFolder {
    /// The agent's folder. `havn join` and `havn agent` need the same one.
    #[arg(long, env = "HAVN_DATA_DIR", default_value = "havn-agent")]
    pub data_dir: PathBuf,
}

/// Which installation on this server a local command is about.
#[derive(Args)]
pub struct Installation {
    /// The installation's settings file. Defaults to ./havn.toml if there is one.
    #[arg(long, env = "HAVN_CONFIG")]
    pub config: Option<PathBuf>,

    /// Where the installation's state is kept. Wins over data_dir in the settings.
    #[arg(long, env = "HAVN_DATA_DIR")]
    pub data_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct RestoreArgs {
    /// Where Havn backed up to: a folder, or an address that starts with
    /// s3:// or sftp://. Its newest backup is used, or the one whose name
    /// (havn-backup-...havnbak) is added to it after a slash.
    #[arg(long)]
    pub from: String,

    /// The copy of the encryption key file the backup was made with.
    #[arg(long)]
    pub key: PathBuf,

    #[command(flatten)]
    pub login: LoginArgs,

    /// The fingerprint of the SFTP server's key, as the page "Havn itself"
    /// showed it. Havn then signs in only if the server shows that key.
    #[arg(long)]
    pub host_key: Option<String>,

    #[command(flatten)]
    pub installation: Installation,
}

/// What Havn signs in with at an address that starts with s3:// or sftp://.
#[derive(Args, Default)]
pub struct LoginArgs {
    /// The access key of S3 storage, or the user on an SFTP server.
    #[arg(long, env = "HAVN_TARGET_USER")]
    pub user: Option<String>,

    /// The secret of the access key, or the password. Better given in the
    /// environment or a file, where no list of commands keeps it.
    #[arg(long, env = "HAVN_TARGET_SECRET", hide_env_values = true)]
    pub secret: Option<String>,

    /// A file with the secret, the password or the private key in it.
    #[arg(long)]
    pub secret_file: Option<PathBuf>,

    /// Where the S3 storage answers, such as https://s3.example.com. Left
    /// out for Amazon S3.
    #[arg(long, env = "HAVN_TARGET_ENDPOINT")]
    pub endpoint: Option<String>,

    /// The region of the S3 storage, such as eu-north-1.
    #[arg(long, env = "HAVN_TARGET_REGION")]
    pub region: Option<String>,
}

#[derive(Args)]
pub struct ServerArgs {
    /// Address to serve the API and web UI on.
    #[arg(long, env = "HAVN_LISTEN", default_value = "127.0.0.1:7080")]
    pub listen: SocketAddr,

    /// The container runtime backend to use on this host.
    #[arg(long, env = "HAVN_RUNTIME", default_value = "docker")]
    pub runtime: String,

    /// The engine's socket, named pipe or URL. Defaults to the backend's own default.
    #[arg(long, env = "HAVN_ENGINE")]
    pub engine: Option<String>,

    /// What Havn calls this server. Defaults to its host name.
    #[arg(long, env = "HAVN_NODE_NAME")]
    pub node_name: Option<String>,

    /// The operator's token for the CLI and the API, of at least 16
    /// characters. If unset or empty, a random one is generated and printed
    /// at start-up.
    #[arg(long, env = "HAVN_BOOTSTRAP_TOKEN", hide_env_values = true)]
    pub bootstrap_token: Option<String>,

    /// The installation's settings and its data directory.
    #[command(flatten)]
    pub installation: Installation,

    /// The address people open Havn at, such as https://havn.example.com.
    /// Passkeys are bound to its host name, which must be a name, not an IP
    /// address. Wins over public_url in the settings. Defaults to
    /// http://localhost and the port listened on.
    #[arg(long, env = "HAVN_PUBLIC_URL")]
    pub public_url: Option<String>,

    /// Where alerts are posted as JSON, such as `https://hooks.example.com/havn`.
    /// It is the channel Webhook on the page Attention, under Alert settings,
    /// and wins over an address given there.
    #[arg(long, env = "HAVN_ALERT_WEBHOOK", hide_env_values = true)]
    pub alert_webhook: Option<String>,

    /// Development mode: things that take time in production are quick,
    /// such as the time a stopping container gets. Not for production.
    #[arg(long)]
    pub dev: bool,

    /// Development only: print an address that signs a browser in without
    /// a passkey, as the person "Developer". Only when listening on this
    /// machine alone (127.0.0.1 or ::1).
    #[arg(long, requires = "dev")]
    pub no_passkey: bool,

    #[command(flatten)]
    pub proxy: ProxyArgs,

    #[command(flatten)]
    pub storage: StorageArgs,
}

/// Object storage: buckets spoken to with the S3 protocol.
#[derive(Args)]
pub struct StorageArgs {
    /// Serve object storage, on --storage-listen. Also on when
    /// --storage-listen or storage_listen in the settings is given.
    #[arg(long = "storage", env = "HAVN_STORAGE", value_parser = switch)]
    pub on: bool,

    /// Where S3 clients connect, such as 0.0.0.0:7090. Wins over
    /// storage_listen in the settings. Defaults to 127.0.0.1:7090.
    #[arg(long, env = "HAVN_STORAGE_LISTEN")]
    pub storage_listen: Option<SocketAddr>,

    /// The address S3 clients and apps are told to use, such as
    /// https://s3.example.com. Wins over storage_url in the settings.
    /// Defaults to this machine on the port listened on.
    #[arg(long, env = "HAVN_STORAGE_URL")]
    pub storage_url: Option<String>,
}

/// The reverse proxy that puts apps on the network.
#[derive(Args)]
pub struct ProxyArgs {
    /// Run the reverse proxy: apps are served at their addresses and
    /// domains, and a deploy's traffic step moves requests gradually.
    #[arg(long = "proxy", env = "HAVN_PROXY", value_parser = switch)]
    pub enabled: bool,

    /// Where the proxy listens for HTTP. [::] is every address of this
    /// server, over IPv6 and IPv4; 0.0.0.0 is those of IPv4 alone.
    #[arg(long, env = "HAVN_PROXY_HTTP", default_value = "[::]:80")]
    pub proxy_http: SocketAddr,

    /// Where the proxy listens for HTTPS, for the hosts it has certificates for.
    #[arg(long, env = "HAVN_PROXY_HTTPS", default_value = "[::]:443")]
    pub proxy_https: SocketAddr,

    /// The ACME directory certificates are asked from. Wins over
    /// acme_directory in the settings; Let's Encrypt when neither is set.
    /// Let's Encrypt's staging server, for trying Havn out, is
    /// https://acme-staging-v02.api.letsencrypt.org/directory
    #[arg(long, env = "HAVN_ACME_DIRECTORY")]
    pub acme_directory: Option<String>,

    /// Development only: send every web container's requests to this
    /// address and bypass per-container HTTP checks.
    #[arg(long, requires = "dev")]
    pub dev_upstream: Option<SocketAddr>,
}

/// Commands that talk to a running server. The verbs follow Dokku's.
#[derive(Subcommand)]
pub enum ClientCommand {
    /// List apps.
    #[command(name = "apps:list")]
    AppsList,

    /// Create an app.
    #[command(name = "apps:create")]
    AppsCreate {
        /// What to call it: up to 30 lower-case letters, digits and hyphens, a
        /// letter first.
        name: String,
    },

    /// Stop an app's containers and delete it with its releases, variables,
    /// domains, jobs, logs and pushed code, and its volumes, data included.
    #[command(name = "apps:destroy")]
    AppsDestroy {
        /// The app's name.
        name: String,
        /// Say that you mean it. Without this nothing is deleted.
        #[arg(long)]
        yes: bool,
    },

    /// Deploy a container image, or code built from its Dockerfile on the
    /// server, as a new release of an app. The deploy carries on on the
    /// server; watch it in the web UI, or here with --wait.
    #[command(group(ArgGroup::new("source").required(true)))]
    Deploy {
        /// The app's name.
        app: String,
        /// An image reference, such as ghcr.io/org/app:1.4.2.
        #[arg(long, group = "source")]
        image: Option<String>,
        /// A Git repository's HTTPS address, such as
        /// https://github.com/acme/shop. A token for a private one is given
        /// in the web UI.
        #[arg(long, groups = ["source", "code"])]
        git: Option<String>,
        /// Code pushed to Havn with `git push`: from now on each push of the
        /// branch is deployed. Prints how to push, and deploys what was
        /// pushed last.
        #[arg(long, groups = ["source", "code"])]
        push: bool,
        /// With --git or --push: the branch to build, or with --git a tag.
        /// The app's own when left out.
        #[arg(long, requires = "code")]
        branch: Option<String>,
        /// With --git or --push: the Dockerfile's path inside the build
        /// folder.
        #[arg(long, requires = "code")]
        dockerfile: Option<String>,
        /// With --git or --push: the folder the build starts from.
        #[arg(long, requires = "code")]
        context: Option<String>,
        /// Print the deploy's log until it ends, and fail unless it
        /// succeeded. For CI.
        #[arg(long)]
        wait: bool,
    },

    /// Go back to an earlier release of an app, as a new deploy.
    Rollback {
        /// The app's name.
        app: String,
        /// The release to go back to, such as v3.
        #[arg(value_parser = release)]
        release: u32,
    },

    /// Print or set what an app runs once before each deploy of new code goes
    /// live, such as a database migration.
    #[command(name = "release:command")]
    ReleaseCommand {
        /// The app's name.
        app: String,
        /// The command, in quotes: "bin/migrate --yes". It runs in the shell
        /// of the image, in place of its entrypoint, with as much CPU and
        /// memory as a replica of web. An empty one, "", takes it away. Left
        /// out, the one that is set is printed.
        command: Option<String>,
    },

    /// Print or set whether each deploy of an app stops the old containers
    /// before it starts the new ones. For a program that does not start while
    /// another copy has its files open. Nothing answers visitors meanwhile.
    #[command(name = "release:stop-first")]
    StopFirst {
        /// The app's name.
        app: String,
        /// "on" or "off". Left out, it is printed which of them it is.
        #[arg(value_parser = on_or_off, value_name = "ON|OFF")]
        on: Option<bool>,
    },

    /// Print what the scan of a release's image found: secrets, and known
    /// holes in its packages. An image is scanned when it is deployed, while
    /// one of the two rules about that is on.
    #[command(name = "release:scan")]
    ReleaseScan {
        /// The app's name.
        app: String,
        /// The release, such as v3. The newest one when left out.
        #[arg(value_parser = release)]
        release: Option<u32>,
    },

    /// Run a job of an app now, beside its schedule. If a run of it is still
    /// going, what the job says about that counts.
    #[command(name = "jobs:run")]
    JobsRun {
        /// The app's name.
        app: String,
        /// The job's name, as the app's page Jobs has it.
        job: String,
    },

    /// Print the newest lines an app's containers wrote.
    Logs {
        /// The app's name.
        app: String,
    },

    /// List an app's processes: what each runs, its replicas and its limits.
    #[command(name = "ps:list")]
    PsList {
        /// The app's name.
        app: String,
    },

    /// Give an app a process that works in the background, for example
    /// `havn ps:add shop worker "bin/worker"`. It goes live as a deploy.
    #[command(name = "ps:add")]
    PsAdd {
        /// The app's name.
        app: String,
        /// What to call the process.
        process: String,
        /// What it runs, in quotes, in the shell of the image and in place of
        /// its entrypoint. A command can call that: "/entrypoint.sh bin/worker".
        command: String,
    },

    /// Change what a process runs. It goes live as a deploy.
    #[command(name = "ps:command")]
    PsCommand {
        /// The app's name.
        app: String,
        /// The process, such as web.
        process: String,
        /// What it runs, in quotes, in the shell of the image and in place of
        /// its entrypoint. An empty one, "", is the image's own command and
        /// entrypoint.
        command: String,
    },

    /// Take a background process away from an app, as a deploy.
    #[command(name = "ps:remove")]
    PsRemove {
        /// The app's name.
        app: String,
        /// The process, such as web.
        process: String,
        /// Say that you mean it. Without this nothing is removed.
        #[arg(long)]
        yes: bool,
    },

    /// List an app's volumes: where each appears, how full it is, the server
    /// it is on, and its newest backup.
    #[command(name = "volumes:list")]
    VolumesList {
        /// The app's name.
        app: String,
    },

    /// Give a process disk that outlives its containers, for example
    /// `havn volumes:add shop web /var/lib/shop --size 10`. The process sees
    /// it from its next restart.
    #[command(name = "volumes:add")]
    VolumesAdd {
        /// The app's name.
        app: String,
        /// The process, such as web.
        process: String,
        /// Where the process finds it: a full path.
        mount: String,
        /// What it is meant to hold, in GiB. `havn volumes:list` compares that
        /// with what is used. Nothing stops it from growing further, and Havn
        /// sends no alert.
        #[arg(long, value_name = "GIB")]
        size: u32,
    },

    /// Delete a volume and all that is on it, once no container has it open.
    /// Its backups are kept for a while.
    #[command(name = "volumes:remove")]
    VolumesRemove {
        /// The app's name.
        app: String,
        /// The volume's name, as volumes:list has it.
        volume: String,
        /// Say that you mean it. Without this nothing is deleted.
        #[arg(long)]
        yes: bool,
    },

    /// Restart the containers of a process, one at a time.
    #[command(name = "ps:restart")]
    PsRestart {
        /// The app's name.
        app: String,
        /// The process, such as web.
        process: String,
    },

    /// Stop an app's containers. Its releases are kept.
    #[command(name = "ps:stop")]
    PsStop {
        /// The app's name.
        app: String,
    },

    /// Start an app that was stopped.
    #[command(name = "ps:start")]
    PsStart {
        /// The app's name.
        app: String,
    },

    /// Set the replicas of a process, for example `havn ps:scale shop web=3`.
    #[command(name = "ps:scale")]
    PsScale {
        /// The app's name.
        app: String,
        /// <process>=<replicas>
        scale: String,
    },

    /// Show every node and container with its current load.
    Fleet,

    /// Update Havn itself to its newest version, and wait until that runs.
    ///
    /// Containers keep running. For about 20 seconds, while Havn restarts,
    /// nothing answers at the web UI, the API, object storage and the apps'
    /// addresses that Havn's proxy serves. If the new version does not stay
    /// up, the version before is put back.
    Update {
        /// Only say whether there is a newer version.
        #[arg(long)]
        check: bool,
    },

    /// Set where Havn's own data is backed up to, every hour.
    #[command(name = "backup:target")]
    BackupTarget {
        /// A folder on the server that is on another disk or a network
        /// share, or an address such as s3://backups/havn or
        /// sftp://nas.example.com/havn.
        address: String,
        #[command(flatten)]
        login: LoginArgs,
    },

    /// Back up Havn's own data now, and wait for the end.
    #[command(name = "backup:now")]
    BackupNow,

    /// Have a Havn that was made with `havn restore` take over from the old
    /// one. Until then it makes no backups by itself and writes nothing to
    /// the backup targets. The old one has to be off for good.
    #[command(name = "backup:take-over")]
    BackupTakeOver {
        /// Say that the old Havn is off for good. Without this nothing is
        /// done.
        #[arg(long)]
        yes: bool,
    },

    /// Give Havn a credential for a DNS provider, which wildcard
    /// certificates are proven with, and wait until the provider has said
    /// whether it is good.
    #[command(name = "dns:set")]
    DnsSet {
        #[command(flatten)]
        whose: Wildcards,
        /// cloudflare, route53, desec or gandi.
        #[arg(long, value_parser = dns_provider)]
        provider: &'static str,
        /// The provider's API token; for Route 53 an access key id and its
        /// secret with a colon between them, the id first. Rather set the
        /// variable than type it into a command.
        #[arg(long, env = "HAVN_DNS_CREDENTIAL", hide_env_values = true)]
        credential: String,
    },

    /// Forget the credential for a DNS provider. Wildcard certificates are
    /// not renewed without one.
    #[command(name = "dns:remove")]
    DnsRemove {
        #[command(flatten)]
        whose: Wildcards,
        /// Say that you mean it. Without this nothing is removed.
        #[arg(long)]
        yes: bool,
    },

    /// Show where alerts go: email, chats and a webhook.
    #[command(name = "alerts:channels")]
    AlertsChannels,

    /// Set up the email server that alerts and invitations go out through.
    #[command(name = "alerts:email")]
    AlertsEmail(EmailArgs),

    /// Post alerts to a chat or a program, at the address of its incoming
    /// webhook.
    #[command(name = "alerts:address")]
    AlertsAddress {
        /// Whoever has it can post there, so rather set the variable than
        /// type it into a command.
        #[arg(env = "HAVN_ALERT_ADDRESS", hide_env_values = true)]
        address: String,
        /// What reads it: slack, mattermost, teams or webhook (JSON, for a
        /// program). Can be left out when the address shows it.
        #[arg(long, value_parser = channel)]
        channel: Option<ChannelKind>,
    },

    /// Send alerts through a channel that was switched off.
    #[command(name = "alerts:on")]
    AlertsOn {
        /// email, slack, mattermost, teams or webhook.
        #[arg(value_parser = channel)]
        channel: ChannelKind,
    },

    /// Send no alerts through a channel. It stays set up.
    #[command(name = "alerts:off")]
    AlertsOff {
        /// email, slack, mattermost, teams or webhook.
        #[arg(value_parser = channel)]
        channel: ChannelKind,
    },

    /// Send a test message through a channel, and wait until it is known
    /// whether it arrived.
    #[command(name = "alerts:test")]
    AlertsTest {
        /// email, slack, mattermost, teams or webhook.
        #[arg(value_parser = channel)]
        channel: ChannelKind,
    },

    /// Forget where a channel goes, with its address or password.
    #[command(name = "alerts:remove")]
    AlertsRemove {
        /// email, slack, mattermost, teams or webhook.
        #[arg(value_parser = channel)]
        channel: ChannelKind,
        /// Say that you mean it. Without this nothing is removed.
        #[arg(long)]
        yes: bool,
    },

    #[command(flatten)]
    Variable(VariableCommand),
    #[command(flatten)]
    Volume(VolumeCommand),
    #[command(flatten)]
    Database(DatabaseCommand),
    #[command(flatten)]
    Storage(StorageCommand),

    #[command(flatten)]
    Market(MarketCommand),
    #[command(flatten)]
    Server(ServerCommand),
    #[command(flatten)]
    Person(PersonCommand),
}

/// What the operator can do about who gets in, also while nobody can sign in.
#[derive(Subcommand)]
pub enum PersonCommand {
    /// List the people who can sign in, and the invitations that wait.
    #[command(name = "people:list")]
    List,

    /// Invite somebody and print the link that lets them in. Only the
    /// operator's token may.
    #[command(name = "people:invite")]
    Invite {
        /// Their email address.
        email: String,
    },

    /// Print a new link for somebody. Whoever is here already makes another
    /// passkey with it, for when none of theirs works any more, and keeps those
    /// they have. For somebody who was only invited it takes the place of the
    /// link before. Only the operator's token may.
    #[command(name = "people:link")]
    Link {
        /// Their email address.
        email: String,
    },
}

/// What can be asked about the servers apps run on.
#[derive(Subcommand)]
pub enum ServerCommand {
    /// List the servers, and whether each reports and takes containers.
    #[command(name = "servers:list")]
    List,

    /// Print what happened to a server, newest first: also which containers
    /// could not be moved off it, and why.
    #[command(name = "servers:history")]
    History {
        /// The server's name.
        server: String,
    },

    /// Make a join token and print the command that makes another server
    /// join. It works once, for a day. An earlier one stops working.
    #[command(name = "servers:token")]
    Token,

    /// Place no new containers on a server. What runs there keeps running.
    #[command(name = "servers:close")]
    Close {
        /// The server's name.
        server: String,
    },

    /// Place containers on a server again. Also calls off emptying it.
    #[command(name = "servers:open")]
    Open {
        /// The server's name.
        server: String,
    },

    /// Move the containers of a server to the others, a few at a time.
    #[command(name = "servers:empty")]
    Empty {
        /// The server's name.
        server: String,
        /// Do it. Without this it says what would move and what would not.
        #[arg(long)]
        yes: bool,
    },

    /// Take a server out, after moving its containers to the others.
    #[command(name = "servers:remove")]
    Remove {
        /// The server's name.
        server: String,
        /// Do it. Without this it says what would move and what would not.
        #[arg(long)]
        yes: bool,
    },

    /// Remove what nothing uses from a server's disk: old images, stopped
    /// containers and the build cache. Volumes stay.
    #[command(name = "servers:clean-up")]
    CleanUp {
        /// The server's name.
        server: String,
        /// Do it. Without this it says what would go.
        #[arg(long)]
        yes: bool,
    },

    /// Print or set when Havn cleans up servers by itself, and how many
    /// images it built are kept for each app. A release whose image is gone
    /// cannot be rolled back to.
    #[command(name = "servers:auto-clean")]
    AutoClean {
        /// "on" or "off". Left out, it stays as it is.
        #[arg(value_parser = on_or_off, value_name = "ON|OFF")]
        on: Option<bool>,
        /// From how full a disk Havn cleans up, in percent.
        #[arg(long, value_name = "PERCENT")]
        from: Option<u32>,
        /// How many of the newest builds of each app are kept.
        #[arg(long, value_name = "BUILDS")]
        keep: Option<u32>,
    },

    /// Start what a server that no longer reports ran on the other servers.
    #[command(name = "servers:give-up")]
    GiveUp {
        /// The server's name.
        server: String,
        /// Do it. Without this it says what would start elsewhere.
        #[arg(long)]
        yes: bool,
    },
}

/// What can be asked about an app's variables.
#[derive(Subcommand)]
pub enum VariableCommand {
    /// List an app's variables, and the changes that wait to be released. Of a
    /// secret it says only that there is one.
    #[command(name = "variables:list")]
    List {
        /// The app's name.
        app: String,
    },

    /// Save changes to an app's variables, for example
    /// `havn variables:set shop GREETING="Hello" LOG_LEVEL=debug`. What runs
    /// keeps the old values until `havn variables:release`.
    ///
    /// For a secret, give the name alone. Its value is read from the standard
    /// input or from --file, because other users of a computer can see what is
    /// typed into a command. That is also the way for a value of several lines.
    #[command(name = "variables:set")]
    Set {
        /// The app's name.
        app: String,
        /// The names and their new values. Or one name alone, whose value is
        /// then read from the standard input or from --file.
        #[arg(required = true, value_name = "NAME=VALUE")]
        variables: Vec<String>,
        /// Keep the value secret. A secret stays one without this, and a new
        /// variable whose name looks like a secret, such as API_KEY, becomes one.
        #[arg(long)]
        secret: bool,
        /// A file with the value of the one name in it.
        #[arg(long)]
        file: Option<PathBuf>,
    },

    /// Take variables away from an app. What runs keeps them until
    /// `havn variables:release`.
    #[command(name = "variables:remove")]
    Remove {
        /// The app's name.
        app: String,
        /// The names of the variables.
        #[arg(required = true)]
        names: Vec<String>,
    },

    /// Make every change of an app's variables that waits live, those of other
    /// people too. An app that runs gets them with a new release.
    #[command(name = "variables:release")]
    Release {
        /// The app's name.
        app: String,
        /// Print the deploy's log until it ends, and fail unless it
        /// succeeded.
        #[arg(long)]
        wait: bool,
    },
}

/// What can be asked about the backups of apps' volumes.
#[derive(Subcommand)]
pub enum VolumeCommand {
    /// List the backups of a volume, newest first. Without a volume: every
    /// volume with its newest one, also those that are deleted and whose
    /// backups are still kept.
    #[command(name = "volumes:backups")]
    Backups {
        /// The volume's name. Left out, all are listed.
        volume: Option<String>,
    },

    /// Back up a volume now.
    #[command(name = "volumes:backup")]
    Backup {
        /// The volume's name, as volumes:list has it.
        volume: String,
    },

    /// Download a backup, a gzipped tar. One that is only at the backup
    /// target is fetched from there first.
    #[command(name = "volumes:download")]
    Download {
        /// The volume's name, as volumes:list has it.
        volume: String,
        /// The number of the backup, as volumes:backups lists it.
        #[arg(long)]
        backup: u32,
        /// The file to write. Left out, VOLUME-NUMBER.tar.gz in this folder.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Restore a backup over a volume, or into a new one:
    /// `havn volumes:restore shop-data-1a2b3c4d --backup 3 --mount /old-data`.
    #[command(name = "volumes:restore", group(ArgGroup::new("into").required(true)))]
    Restore {
        /// The volume's name, as volumes:list has it.
        volume: String,
        /// The number of the backup, as volumes:backups lists it.
        #[arg(long)]
        backup: u32,
        /// Have this volume hold what is in the backup and nothing else, the
        /// same one or another. Its app is stopped meanwhile. What is on it
        /// is backed up first.
        #[arg(long, value_name = "VOLUME", group = "into")]
        over: Option<String>,
        /// Make a new volume of it, which a process finds at this path from
        /// its next restart.
        #[arg(long, value_name = "PATH", group = "into")]
        mount: Option<String>,
        /// The app that gets the new volume. Left out, the one the backup is
        /// of.
        #[arg(long, requires = "mount")]
        app: Option<String>,
        /// The process that gets it. Left out, the one the backup is of.
        #[arg(long, requires = "mount")]
        process: Option<String>,
        /// Do it without asking, with --over.
        #[arg(long, requires = "over")]
        yes: bool,
    },

    /// Back up a volume every night. New volumes are.
    #[command(name = "volumes:nightly-on")]
    NightlyOn {
        /// The volume's name, as volumes:list has it.
        volume: String,
    },

    /// Back up a volume at night no more.
    #[command(name = "volumes:nightly-off")]
    NightlyOff {
        /// The volume's name, as volumes:list has it.
        volume: String,
        /// Do it without asking.
        #[arg(long)]
        yes: bool,
    },

    /// Stop the app while its volume is copied, every night too: for files
    /// that must all be of one moment, such as an SQLite database.
    #[command(name = "volumes:pause-on")]
    PauseOn {
        /// The volume's name, as volumes:list has it.
        volume: String,
    },

    /// Let the app go on while its volume is copied.
    #[command(name = "volumes:pause-off")]
    PauseOff {
        /// The volume's name, as volumes:list has it.
        volume: String,
    },
}

/// What can be asked about databases and their backups.
#[derive(Subcommand)]
pub enum DatabaseCommand {
    /// List the databases with their newest backup.
    #[command(name = "db:list")]
    List,

    /// List the backups of a database, newest first.
    #[command(name = "db:backups")]
    Backups {
        /// The database's name.
        name: String,
    },

    /// Back up a database now.
    #[command(name = "db:backup")]
    Backup {
        /// The database's name.
        name: String,
    },

    /// Download a backup. One that is only at the backup target is fetched
    /// from there first.
    #[command(name = "db:download")]
    Download {
        /// The database's name.
        name: String,
        /// The number of the backup, as db:backups lists it.
        #[arg(long)]
        backup: u32,
        /// The file to write. Left out, NAME-NUMBER.dump in this folder.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Restore a backup into a new database beside the one it is of.
    #[command(name = "db:restore")]
    Restore {
        /// The database's name.
        name: String,
        /// The number of the backup, as db:backups lists it.
        #[arg(long)]
        backup: u32,
        /// Put it over what the database holds now instead. What it holds is
        /// backed up first.
        #[arg(long)]
        over_live: bool,
        /// Do it without asking, with --over-live.
        #[arg(long, requires = "over_live")]
        yes: bool,
    },

    /// Restore the newest backup into a throwaway copy, to prove it can be.
    #[command(name = "db:restore-test")]
    RestoreTest {
        /// The database's name.
        name: String,
    },

    /// Say what stands in the way of an upgrade, and guess how long the
    /// database would not answer. Changes nothing.
    #[command(name = "db:upgrade-check")]
    UpgradeCheck {
        /// The database's name.
        name: String,
        /// The version to go to, such as 18.7.
        #[arg(long)]
        to: String,
    },

    /// Upgrade a database to a newer version, and wait for how that ends.
    #[command(name = "db:upgrade")]
    Upgrade {
        /// The database's name.
        name: String,
        /// The version to go to, such as 18.7.
        #[arg(long)]
        to: String,
        /// Do it without asking.
        #[arg(long)]
        yes: bool,
    },

    /// Copy every backup of a database or a volume, and every bucket, to
    /// another server.
    #[command(name = "db:copy-to")]
    CopyTo {
        /// An address such as s3://backups/databases or
        /// sftp://nas.example.com/databases.
        address: String,
        #[command(flatten)]
        login: LoginArgs,
    },

    /// Copy backups and buckets to another server no more. What is there
    /// stays there.
    #[command(name = "db:copy-stop")]
    CopyStop {
        /// Do it without asking.
        #[arg(long)]
        yes: bool,
    },
}

/// What can be asked about the marketplace.
#[derive(Subcommand)]
pub enum MarketCommand {
    /// List what the marketplace has.
    #[command(name = "market:list")]
    List {
        /// Words to look for, such as files or blog.
        words: Vec<String>,
    },

    /// Install a program from the marketplace as a new app, with its
    /// database, its volumes and its passwords.
    #[command(name = "market:install")]
    Install {
        /// What to install, as market:list has it, such as wordpress.
        item: String,
        /// What to call the app. What was installed gives its own name when
        /// left out.
        name: Option<String>,
        /// The server to put it on. The first with room when left out.
        #[arg(long)]
        node: Option<String>,
        /// Wait until it runs, printing its deploy's log. Fails when the
        /// deploy does.
        #[arg(long)]
        wait: bool,
    },
}

/// What can be asked about buckets.
#[derive(Subcommand)]
pub enum StorageCommand {
    /// List the buckets with their newest copy.
    #[command(name = "storage:list")]
    List,

    /// Create a bucket for objects, spoken to with the S3 protocol.
    #[command(name = "storage:create")]
    Create {
        /// What to call it: 3 to 63 lower-case letters, digits and hyphens.
        name: String,
    },

    /// Create an access key for one bucket and print its secret, once.
    #[command(name = "storage:key")]
    Key {
        /// The bucket's name.
        bucket: String,
        /// What the key is for, so it can be recognised later.
        #[arg(long)]
        label: String,
        /// The key may read and list, and nothing more.
        #[arg(long)]
        read_only: bool,
    },

    /// Delete the objects of a bucket by age, every night.
    #[command(name = "storage:expire", group(ArgGroup::new("when").required(true)))]
    Expire {
        /// The bucket's name.
        bucket: String,
        /// Delete what was last written more than this many days ago.
        #[arg(long, group = "when")]
        days: Option<u32>,
        /// Delete nothing by age any more.
        #[arg(long, group = "when")]
        never: bool,
        /// Do it without asking, with --days.
        #[arg(long)]
        yes: bool,
    },

    /// Copy a bucket to the backup target now.
    #[command(name = "storage:copy")]
    Copy {
        /// The bucket's name.
        bucket: String,
    },

    /// Copy a bucket to the backup target every night. New buckets are.
    #[command(name = "storage:copy-start")]
    CopyStart {
        /// The bucket's name.
        bucket: String,
    },

    /// Copy a bucket no more.
    #[command(name = "storage:copy-stop")]
    CopyStop {
        /// The bucket's name.
        bucket: String,
        /// Do it without asking.
        #[arg(long)]
        yes: bool,
    },

    /// List the copies of a bucket, newest first.
    #[command(name = "storage:copies")]
    Copies {
        /// The bucket's name.
        bucket: String,
    },

    /// Put what was deleted from a bucket or changed in it since a copy
    /// back. What was added since stays.
    #[command(name = "storage:put-back")]
    PutBack {
        /// The bucket's name.
        bucket: String,
        /// The copy, as storage:copies lists it.
        #[arg(long)]
        copy: String,
        /// Do it without asking.
        #[arg(long)]
        yes: bool,
    },
}

/// Whose wildcards a DNS credential is for.
#[derive(Args)]
pub struct Wildcards {
    /// The app whose wildcard domains it proves.
    #[arg(required_unless_present = "default_addresses")]
    app: Option<String>,
    /// It proves the one certificate for the default addresses of all apps.
    #[arg(long, conflicts_with = "app")]
    default_addresses: bool,
}

impl Wildcards {
    /// The app, or Havn itself for the default addresses.
    pub fn owner(self) -> String {
        self.app.unwrap_or_else(|| HAVN.to_owned())
    }
}

/// A DNS provider by its name, however it is written: `route53` too.
fn dns_provider(text: &str) -> Result<&'static str, String> {
    let plain = |name: &str| name.replace(' ', "").to_lowercase();
    DNS_PROVIDERS
        .into_iter()
        .find(|name| plain(name) == plain(text))
        .ok_or_else(|| format!("there are {}", DNS_PROVIDERS.join(", ")))
}

/// The email server Havn hands its messages to.
#[derive(Debug, Args)]
pub struct EmailArgs {
    /// The server's name, such as smtp.example.com.
    #[arg(long)]
    pub host: String,
    /// The usual one for the encryption when left out: 587, 465 or 25.
    #[arg(long)]
    pub port: Option<u16>,
    /// How the connection is encrypted: starttls, tls (from the start), or
    /// none, for a relay of your own that asks for no login.
    #[arg(long, value_parser = security, default_value = "starttls")]
    pub security: Security,
    /// Leave it out when the server asks for no login.
    #[arg(long, default_value = "")]
    pub user: String,
    /// The user's password. Rather set the variable than type it into a
    /// command. Left out, the one Havn has stays, if the server and the user
    /// do too.
    #[arg(
        long,
        env = "HAVN_SMTP_PASSWORD",
        hide_env_values = true,
        default_value = "",
        hide_default_value = true
    )]
    pub password: String,
    /// The address Havn's email comes from, such as havn@example.com.
    #[arg(long)]
    pub from: String,
}

/// A channel by its name, however it is capitalised.
fn channel(text: &str) -> Result<ChannelKind, &'static str> {
    ChannelKind::named(text).ok_or("there are email, slack, mattermost, teams and webhook")
}

fn security(text: &str) -> Result<Security, &'static str> {
    Security::parse(text).ok_or("there are starttls, tls and none")
}

/// A switch that a variable sets: the usual words for yes and no, however they
/// are capitalised. An empty variable is one that is not set.
fn switch(text: &str) -> Result<bool, &'static str> {
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "" | "false" | "no" | "off" | "0" => Ok(false),
        _ => Err("it is on with true, yes, on or 1, and off with false, no, off or 0"),
    }
}

/// A release's number, also as the web UI writes it: `v3`.
fn release(text: &str) -> Result<u32, ParseIntError> {
    text.strip_prefix('v').unwrap_or(text).parse()
}

fn on_or_off(text: &str) -> Result<bool, &'static str> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("say on or off"),
    }
}

#[cfg(test)]
mod documentation;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::{CommandFactory as _, Parser as _};
    use havn_ui_contract::data::Backend;
    use havn_ui_core::Route;
    use havn_ui_core::kit::{Effect, Part};
    use havn_ui_core::route::{AdminTab, AppTab, AttentionTab};
    use havn_ui_demo::{Harness, World};

    use super::{Cli, ClientCommand, Command, DNS_PROVIDERS};

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    /// The `havn …` lines on screen: commands a person is meant to copy.
    fn printed<B: Backend>(h: &Harness<B>, into: &mut BTreeSet<String>) {
        let mut line = |text: &str| {
            // The program from the archive, before it is installed.
            let text = text.strip_prefix("./").unwrap_or(text);
            if text.starts_with("havn ") {
                into.insert(text.to_owned());
            }
        };
        h.frame().walk(&mut |part| match part {
            Part::Text(text) => text
                .0
                .iter()
                .filter(|span| span.mono)
                .for_each(|span| line(&span.text)),
            Part::Label(label) => label.lines().for_each(&mut line),
            _ => {}
        });
    }

    #[test]
    fn every_command_the_screens_print_on_a_server_is_one() {
        let mut routes = vec![
            Route::Fleet,
            Route::Apps,
            Route::Databases,
            Route::Market(None),
            Route::MarketItem("wordpress".into()),
            Route::DatabaseNew(None),
            Route::Storage,
            Route::Volume("reports-var-cache-reports".into()),
            Route::Analytics,
            Route::Account,
        ];
        routes.extend(AdminTab::ALL.map(Route::Admin));
        routes.extend(AttentionTab::ALL.map(Route::Attention));

        let mut lines = BTreeSet::new();
        // An installation with a lot in it, and one with nothing.
        for world in [World::seeded(), World::first_run()] {
            let mut data = world.data.clone();
            data.capabilities.server = true;
            let tabs = data.apps.iter().flat_map(|app| {
                let name = app.name.clone();
                AppTab::ALL.map(move |tab| Route::App(name.clone(), tab))
            });
            for route in routes.iter().cloned().chain(tabs) {
                let h = Harness::over(world.clone(), data.now(), route);
                printed(&h, &mut lines);
                // And what one press on the page shows.
                let mut buttons = Vec::new();
                h.frame().walk(&mut |part| {
                    if let Part::Button(button) = part
                        && button.is_enabled()
                        && button.effect == Effect::Local
                    {
                        buttons.push(button.action.clone());
                    }
                });
                for action in buttons {
                    let mut h = h.clone();
                    printed(h.act(action), &mut lines);
                }
            }
        }

        for known in [
            "havn apps:create",
            "havn market:install",
            "havn deploy",
            "havn key:export",
            "havn restore",
        ] {
            assert!(
                lines.iter().any(|line| line.starts_with(known)),
                "`{known}` was not found, so this test does not look where it should: {lines:?}"
            );
        }
        for line in &lines {
            // What follows a `>` is the shell's.
            let command = line.split(" > ").next().unwrap_or(line);
            if let Err(error) = Cli::try_parse_from(command.split_whitespace()) {
                panic!("the screens print `{line}`, and havn says: {error}");
            }
        }
    }

    #[test]
    fn a_dns_credential_is_for_an_app_or_for_the_default_addresses() {
        let set = |rest: &[&str]| {
            let line = ["havn", "dns:set", "--provider", "route53"];
            let line = line.iter().chain(rest).chain(&["--credential", "a:b"]);
            match Cli::try_parse_from(line).ok()?.command {
                Command::Client(ClientCommand::DnsSet {
                    whose, provider, ..
                }) => Some((whose.owner(), provider)),
                _ => None,
            }
        };
        assert_eq!(set(&["shop"]), Some(("shop".to_owned(), "Route 53")));
        let everyone = Some(("Havn".to_owned(), "Route 53"));
        assert_eq!(set(&["--default-addresses"]), everyone);
        assert_eq!(set(&[]), None);
        assert_eq!(set(&["shop", "--default-addresses"]), None);
        for name in DNS_PROVIDERS {
            assert_eq!(super::dns_provider(name), Ok(name));
        }
        assert_eq!(super::dns_provider("desec"), Ok("deSEC"));
        assert!(super::dns_provider("elsewhere").is_err());
    }

    #[test]
    fn every_argument_and_option_is_explained() {
        fn unexplained(command: &clap::Command, into: &mut Vec<String>) {
            for argument in command.get_arguments() {
                if argument.get_help().is_none() {
                    into.push(format!("{} {argument}", command.get_name()));
                }
            }
            for command in command.get_subcommands() {
                unexplained(command, into);
            }
        }
        let mut missing = Vec::new();
        unexplained(&Cli::command(), &mut missing);
        assert!(missing.is_empty(), "{missing:#?}");
    }

    #[test]
    fn a_switch_takes_the_usual_words_and_an_empty_variable_is_not_set() {
        for on in ["true", "TRUE", "Yes", "on", "1"] {
            assert_eq!(super::switch(on), Ok(true), "{on}");
        }
        for off in ["false", "No", "OFF", "0", "", " "] {
            assert_eq!(super::switch(off), Ok(false), "{off}");
        }
        assert!(super::switch("maybe").is_err());

        // The options themselves take no word.
        let server = |rest: &[&str]| {
            let line = ["havn", "server"].iter().chain(rest);
            match Cli::try_parse_from(line).ok()?.command {
                Command::Server(args) => Some((args.proxy.enabled, args.storage.on)),
                _ => None,
            }
        };
        assert_eq!(server(&[]), Some((false, false)));
        assert_eq!(server(&["--proxy", "--storage"]), Some((true, true)));
    }

    #[test]
    fn a_release_is_given_as_the_web_ui_writes_it_or_as_a_number() {
        assert_eq!(super::release("v3"), Ok(3));
        assert_eq!(super::release("3"), Ok(3));
        assert!(super::release("latest").is_err());
    }
}
