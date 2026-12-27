//! Redis from the official image.
//!
//! The password lives in an ACL file on the data volume, written on the
//! first start, so a change survives the container being made again.
//! Redis takes several passwords per user, so the one before a change
//! keeps working until it is removed. Both commands that change them can
//! be run again, as they are after a restart or a failure.
//!
//! A backup is a snapshot of one moment, which Redis sends to `redis-cli`
//! as it would to a replica. A server that keeps an append-only file, as
//! these do, reads nothing else when it starts, so a restore checks the
//! snapshot and leaves it on the data volume; the next start makes it the
//! base of a new append-only file, which is how Redis 7 and later store
//! one. What was there before is in place until then.

use std::collections::BTreeMap;

use crate::query::Answer;
use crate::{Credentials, Exec, Instance, Output, ServicePlugin, beside};

/// Redis, one server per database.
#[derive(Clone, Copy, Debug, Default)]
pub struct Redis;

const ACL_FILE: &str = "/data/users.acl";

/// Makes a snapshot that a restore left on the volume the data the server
/// starts with. It is removed last: a start that is cut off begins again.
const TAKE_UP: &str = "cd /data || exit 1; if test -f restore.rdb; then rm -rf restoring && mkdir restoring && ln restore.rdb restoring/appendonly.aof.1.base.rdb && echo 'file appendonly.aof.1.base.rdb seq 1 type b' > restoring/appendonly.aof.manifest && rm -rf appendonlydir && mv restoring appendonlydir && rm restore.rdb || exit 1; fi";

/// Leaves the snapshot `$1` where the next start finds it.
const LEAVE: &str = r#"redis-check-rdb "$1" > /dev/null 2>&1 || { echo "the snapshot is damaged or incomplete" >&2; exit 1; }
cp "$1" /data/restore.part && sync /data/restore.part && mv /data/restore.part /data/restore.rdb"#;

/// Has the server send a snapshot to the file `$1`, and says of a failure
/// the last thing `redis-cli` said.
const TAKE: &str =
    r#"said=$(redis-cli --rdb "$1" 2>&1) || { echo "$said" | tail -n 1 >&2; exit 1; }"#;

/// After [`TAKE`] and [`LEAVE`]: the users and their passwords, which are not
/// in a snapshot, go to the file `$2`, and come from there.
const TAKE_USERS: &str = r#"cp /data/users.acl "$2""#;
const LEAVE_USERS: &str = r#"cp "$2" /data/users.acl"#;

/// Adds up `keys` of every numbered database: `$2` are all of them, and `$4`
/// those that go away by themselves.
fn count_of(keys: &str) -> String {
    format!(
        "redis-cli INFO keyspace | awk -F '[=,]' '/^# Keyspace/ {{ answered = 1 }} /^db/ {{ keys += {keys} }} END {{ if (!answered) exit 1; print keys + 0 }}'"
    )
}

/// Replies `redis-cli` prints, with exit code 0, when a command failed.
const FAILURES: &[&str] = &["ERR", "NOAUTH", "WRONGPASS", "NOPERM", "LOADING", "(error)"];

/// `redis-cli` signed in with the current password.
fn cli(instance: Instance<'_>, script: &str) -> Exec {
    Exec::new(["sh", "-c", script]).env("REDISCLI_AUTH", &instance.credentials.password)
}

/// The same, with `files` as the script's `$1` and so on.
fn cli_with(instance: Instance<'_>, script: &str, files: &[&str]) -> Exec {
    let mut exec = cli(instance, script);
    let words = ["sh"].iter().chain(files);
    exec.command.extend(words.map(|&word| word.to_owned()));
    exec
}

/// Where the users go that are handed over with `file`.
fn users(file: &str) -> String {
    beside(file, "users")
}

impl ServicePlugin for Redis {
    fn kind(&self) -> &'static str {
        "redis"
    }

    fn image(&self, version: &str) -> String {
        format!("redis:{version}")
    }

    fn data_dir(&self, _version: &str) -> &'static str {
        "/data"
    }

    fn env(&self, instance: Instance<'_>) -> BTreeMap<String, String> {
        BTreeMap::from([(
            "REDIS_PASSWORD".to_owned(),
            instance.credentials.password.clone(),
        )])
    }

    fn command(&self, _instance: Instance<'_>) -> Option<Vec<String>> {
        let script = format!(
            "{TAKE_UP}; test -f {ACL_FILE} || echo \"user default on >$REDIS_PASSWORD ~* &* +@all\" > {ACL_FILE}; exec redis-server --aclfile {ACL_FILE} --appendonly yes"
        );
        Some(vec!["sh".to_owned(), "-c".to_owned(), script])
    }

    /// Open question 20, answered: Redis is given as `REDIS_URL`, so an app
    /// can be linked to a SQL database and a Redis at once.
    fn variable(&self) -> &'static str {
        "REDIS_URL"
    }

    /// Redis has numbered databases rather than named ones, and one user.
    fn url(&self, host: &str, port: u16, credentials: &Credentials) -> String {
        format!("redis://default:{}@{host}:{port}/0", credentials.password)
    }

    fn ready(&self, instance: Instance<'_>) -> Exec {
        // It waits for ever otherwise.
        cli(instance, "timeout 5 redis-cli ping")
    }

    fn worked(&self, output: &Output<'_>) -> bool {
        output.ok()
            && !output
                .stdout
                .lines()
                .any(|line| FAILURES.iter().any(|failure| line.starts_with(failure)))
    }

    fn prepare(&self, instance: Instance<'_>) -> Exec {
        cli(instance, "redis-cli ping")
    }

    /// Keeps the current password and drops any earlier one, which nobody
    /// would remove any more.
    fn set_password(&self, instance: Instance<'_>, new: &str) -> Exec {
        cli(
            instance,
            "redis-cli ACL SETUSER default resetpass \">$REDISCLI_AUTH\" \">$NEW\" && redis-cli ACL SAVE",
        )
        .env("NEW", new)
    }

    fn keeps_old_password(&self) -> bool {
        true
    }

    /// Adds the old password before it takes it away, in one change: Redis
    /// refuses to remove one it does not have. Every other password stays,
    /// as another may be on its way in.
    fn drop_old_password(&self, instance: Instance<'_>, old: &str) -> Option<Exec> {
        Some(
            cli(
                instance,
                "redis-cli ACL SETUSER default \">$OLD\" \"<$OLD\" && redis-cli ACL SAVE",
            )
            .env("OLD", old),
        )
    }

    fn dump(&self, instance: Instance<'_>, file: &str) -> Exec {
        cli_with(instance, TAKE, &[file])
    }

    fn restore(&self, instance: Instance<'_>, file: &str, _over: Option<u32>) -> Exec {
        cli_with(instance, LEAVE, &[file])
    }

    fn restores_at_start(&self) -> bool {
        true
    }

    fn count(&self, instance: Instance<'_>) -> Exec {
        cli(instance, &count_of("$2"))
    }

    fn count_lasting(&self, instance: Instance<'_>) -> Exec {
        cli(instance, &count_of("$2 - $4"))
    }

    fn hand_over(&self, instance: Instance<'_>, file: &str) -> Exec {
        let script = format!("{TAKE}\n{TAKE_USERS}");
        cli_with(instance, &script, &[file, &users(file)])
    }

    fn handed_over(&self, file: &str) -> Vec<String> {
        vec![file.to_owned(), users(file)]
    }

    fn take_over(&self, instance: Instance<'_>, file: &str) -> Exec {
        let script = format!("{LEAVE} && {LEAVE_USERS}");
        cli_with(instance, &script, &[file, &users(file)])
    }

    fn counted(&self) -> &'static str {
        "keys"
    }

    fn query(&self, _instance: Instance<'_>, _sql: &str, _write: bool) -> Option<Exec> {
        None
    }

    fn answer(&self, _output: &Output<'_>) -> Answer {
        Answer::Error("Redis is not a SQL database.".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_is_kept_on_the_volume_and_never_in_an_argument() {
        let credentials = Credentials {
            user: "cache".to_owned(),
            password: "pw1".to_owned(),
            admin_password: String::new(),
        };
        let instance = Instance {
            version: "7.4",
            credentials: &credentials,
        };
        let command = Redis.command(instance).unwrap().join(" ");
        assert!(command.contains("--aclfile /data/users.acl"));
        assert!(!command.contains("pw1"));
        let change = Redis.set_password(instance, "pw2");
        assert_eq!(change.env["NEW"], "pw2");
        assert!(!change.command.join(" ").contains("pw2"));
    }

    #[test]
    fn a_snapshot_is_checked_and_becomes_the_data_at_the_next_start() {
        let credentials = Credentials {
            user: "cache".to_owned(),
            password: "pw1".to_owned(),
            admin_password: String::new(),
        };
        let instance = Instance {
            version: "7.4",
            credentials: &credentials,
        };
        let file = "/havn-backups/3.dump";
        for exec in [
            Redis.dump(instance, file),
            Redis.restore(instance, file, None),
        ] {
            assert_eq!(exec.command.last().map(String::as_str), Some(file));
            assert_eq!(exec.env["REDISCLI_AUTH"], "pw1");
        }
        // Only what is whole replaces the data, and in one move.
        let leave = &Redis.restore(instance, file, None).command[2];
        let place = |part: &str| leave.find(part).unwrap();
        assert!(place("redis-check-rdb") < place("cp ") && place("cp ") < place("mv "));
        let start = Redis.command(instance).unwrap()[2].clone();
        let place = |part: &str| start.find(part).unwrap();
        assert!(place("mv restoring appendonlydir") < place("rm restore.rdb"));
        assert!(place("rm restore.rdb") < place("exec redis-server"));
    }

    /// What `exec` changes about the default user.
    fn rules(exec: &Exec) -> &str {
        let script = exec.command.last().unwrap();
        let (_, rules) = script.split_once("SETUSER default ").unwrap();
        rules.split_once(" && ").unwrap().0
    }

    #[test]
    fn a_change_drops_all_but_the_last_password_and_ending_one_can_be_repeated() {
        let credentials = Credentials {
            user: "cache".to_owned(),
            password: "pw2".to_owned(),
            admin_password: String::new(),
        };
        let instance = Instance {
            version: "7.4",
            credentials: &credentials,
        };
        // A password from before pw2, which Havn no longer knows, goes too.
        let change = Redis.set_password(instance, "pw3");
        assert_eq!(change.env["REDISCLI_AUTH"], "pw2");
        assert_eq!(rules(&change), r#"resetpass ">$REDISCLI_AUTH" ">$NEW""#);

        // Redis refuses to remove a password it does not have, and
        // resetpass would take one that is just being set.
        let end = Redis.drop_old_password(instance, "pw1").unwrap();
        assert_eq!(end.env["OLD"], "pw1");
        assert_eq!(rules(&end), r#"">$OLD" "<$OLD""#);
    }

    #[test]
    fn an_error_reply_is_a_failure_even_with_exit_code_zero() {
        let said = |stdout| Output {
            code: 0,
            stdout,
            stderr: "",
        };
        assert!(Redis.worked(&said("PONG\n")));
        assert!(!Redis.worked(&said("NOAUTH Authentication required.\n")));
        assert!(!Redis.worked(&said("LOADING Redis is loading the dataset in memory\n")));
    }
}
