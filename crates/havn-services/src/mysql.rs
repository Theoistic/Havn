//! MySQL from the official image.
//!
//! The image creates the user, its database and a root account on the
//! first start. Apps sign in as the user; Havn's own commands sign in as
//! root over the local socket, with the root password in `MYSQL_PWD`.
//! MySQL keeps a second password per account, so the one before a change
//! keeps working until it is discarded.

use std::collections::BTreeMap;

use crate::query::{Answer, parse_tsv, sentence};
use crate::{Exec, Instance, Output, ServicePlugin, plain};

/// MySQL, one server per database.
#[derive(Clone, Copy, Debug, Default)]
pub struct MySql;

/// Puts the dump in the file `$2` in the place of the database `$1`, which is
/// made anew first, with the character set and the sorting it had. MySQL
/// cannot take that back, so a dump that is cut short is not begun with. The
/// database may be gone already, after a try that was cut off.
///
/// Whoever is still connected is disconnected first: MySQL deletes no table
/// that is in use, and would wait for the end of a transaction that somebody
/// has left open.
///
/// Where the server keeps global transaction ids, dumps used to set those it
/// has gone through. It does not take them a second time, so that part is
/// left out, be it of one line or of several. The rest is read from the
/// client's input: from 9.7 on it refuses `source` unless it is told otherwise
/// in a way that earlier ones do not know.
const RESTORE: &str = r#"tail -n 1 "$2" | grep -q "^-- Dump completed" || { echo "the backup is not whole" >&2; exit 1; }
ask() { mysql -uroot -NB -e "$1"; }
for id in $(ask "select id from information_schema.processlist where user not in ('root', 'event_scheduler', 'system user')"); do
  ask "kill $id"
done 2> /dev/null
ask "create database if not exists \`$1\`" &&
made=$(ask "show create database \`$1\`" | cut -f 2) &&
ask "drop database \`$1\`; $made" || exit 1
LC_ALL=C sed '/^SET @@GLOBAL.GTID_PURGED=.*;$/d; /^SET @@GLOBAL.GTID_PURGED=/,/;$/d' "$2" | mysql -uroot "$1""#;

/// What the client writes before the number of rows that a statement changed.
const DONE: &str = "Query OK, ";

/// `'shop'@'%'`: the account apps sign in as.
fn account(instance: Instance<'_>) -> String {
    format!("'{}'@'%'", instance.credentials.user.replace('\'', "''"))
}

/// Dumps `what` to `file`: a database, or more of `mysqldump`'s options and
/// then one.
fn dump_of(instance: Instance<'_>, file: &str, what: &[&str]) -> Exec {
    let file = format!("--result-file={file}");
    let fixed = [
        "mysqldump",
        "-uroot",
        "--single-transaction",
        "--routines",
        "--triggers",
        "--events",
        "--set-gtid-purged=OFF",
        &file,
    ];
    as_root(instance, &[&fixed, what].concat())
}

/// The rows that `lines` end with, if they do: a line of column names, one for
/// each row, and one that counts the rows.
fn rows(lines: &[&str]) -> Option<Answer> {
    let (last, before) = lines.split_last()?;
    if last.starts_with("Empty set") {
        return Some(Answer::Rows {
            columns: Vec::new(),
            rows: Vec::new(),
        });
    }
    let (count, rest) = last.split_once(' ')?;
    if !rest.starts_with("row in set") && !rest.starts_with("rows in set") {
        return None;
    }
    let names = before.len().checked_sub(count.parse::<usize>().ok()? + 1)?;
    let mut records = parse_tsv(&before[names..]).into_iter();
    Some(Answer::Rows {
        columns: records.next()?,
        rows: records.collect(),
    })
}

/// A command run as root.
fn as_root(instance: Instance<'_>, command: &[&str]) -> Exec {
    Exec::new(command.iter().copied()).env("MYSQL_PWD", &instance.credentials.admin_password)
}

impl ServicePlugin for MySql {
    fn kind(&self) -> &'static str {
        "mysql"
    }

    fn image(&self, version: &str) -> String {
        format!("mysql:{version}")
    }

    fn data_dir(&self, _version: &str) -> &'static str {
        "/var/lib/mysql"
    }

    fn env(&self, instance: Instance<'_>) -> BTreeMap<String, String> {
        let credentials = instance.credentials;
        BTreeMap::from([
            (
                "MYSQL_ROOT_PASSWORD".to_owned(),
                credentials.admin_password.clone(),
            ),
            ("MYSQL_DATABASE".to_owned(), credentials.user.clone()),
            ("MYSQL_USER".to_owned(), credentials.user.clone()),
            ("MYSQL_PASSWORD".to_owned(), credentials.password.clone()),
        ])
    }

    fn ready(&self, instance: Instance<'_>) -> Exec {
        // Over TCP: the image's first-start server skips networking.
        as_root(
            instance,
            &[
                "mysqladmin",
                "ping",
                "--silent",
                // It waits for half a day otherwise.
                "--connect-timeout=5",
                "-h",
                "127.0.0.1",
                "-uroot",
            ],
        )
    }

    fn prepare(&self, instance: Instance<'_>) -> Exec {
        let user = &instance.credentials.user;
        Exec::new([
            "mysql",
            "-h",
            "127.0.0.1",
            "-u",
            user,
            "-D",
            user,
            "-e",
            "select 1",
        ])
        .env("MYSQL_PWD", &instance.credentials.password)
    }

    fn set_password(&self, instance: Instance<'_>, new: &str) -> Exec {
        let statement = format!(
            "ALTER USER {} IDENTIFIED BY '{}' RETAIN CURRENT PASSWORD",
            account(instance),
            plain(new)
        );
        as_root(instance, &["mysql", "-uroot", "-e", &statement])
    }

    fn keeps_old_password(&self) -> bool {
        true
    }

    fn drop_old_password(&self, instance: Instance<'_>, _old: &str) -> Option<Exec> {
        let statement = format!("ALTER USER {} DISCARD OLD PASSWORD", account(instance));
        Some(as_root(instance, &["mysql", "-uroot", "-e", &statement]))
    }

    fn dump(&self, instance: Instance<'_>, file: &str) -> Exec {
        dump_of(instance, file, &[&instance.credentials.user])
    }

    fn restore(&self, instance: Instance<'_>, file: &str, _over: Option<u32>) -> Exec {
        let user = &instance.credentials.user;
        let script = ["bash", "-o", "pipefail", "-c", RESTORE, "bash"];
        as_root(instance, &[&script[..], &[user, file]].concat())
    }

    /// The database itself is made again as well, with the character set and
    /// the sorting it gives new tables. A dump for a restore goes without: a
    /// copy has another name.
    fn hand_over(&self, instance: Instance<'_>, file: &str) -> Exec {
        let made_again = ["--add-drop-database", "--databases"];
        let user = instance.credentials.user.as_str();
        dump_of(instance, file, &[&made_again[..], &[user]].concat())
    }

    fn count(&self, instance: Instance<'_>) -> Exec {
        let statement = format!(
            "select count(*) from information_schema.tables where table_schema = '{}'",
            instance.credentials.user.replace('\'', "''")
        );
        as_root(instance, &["mysql", "-uroot", "-N", "-B", "-e", &statement])
    }

    fn query(&self, instance: Instance<'_>, sql: &str, write: bool) -> Option<Exec> {
        let user = &instance.credentials.user;
        let mode = if write { "READ WRITE" } else { "READ ONLY" };
        let script = format!(
            "SET SESSION max_execution_time = 60000; SET SESSION TRANSACTION {mode}; {sql}"
        );
        // Said twice, `-v` has it count the rows of each statement.
        let fixed = ["mysql", "-u", user, "-D", user, "--batch", "-vv", "-e"];
        Some(
            Exec::new(fixed.into_iter().chain([script.as_str()]))
                .env("MYSQL_PWD", &instance.credentials.password),
        )
    }

    fn answer(&self, output: &Output<'_>) -> Answer {
        if !output.ok() {
            let line = output.stderr.lines().next().unwrap_or_default();
            // `ERROR 1146 (42S02) at line 1: Table 'shop.nope' doesn't exist`
            let message = line.split_once(": ").map_or(line, |(_, rest)| rest);
            if message.contains("READ ONLY transaction") {
                return Answer::ReadOnly {
                    verb: String::new(),
                };
            }
            return Answer::Error(sentence(message));
        }
        // The answer of the last statement is what the output ends with. A
        // value has no line break in it, but may read like any of these lines.
        let mut lines: Vec<&str> = output.stdout.lines().collect();
        while matches!(lines.last(), Some(&("" | "Bye"))) {
            lines.pop();
        }
        if let Some(rows) = rows(&lines) {
            return rows;
        }
        // Another line may follow the count: "Rows matched: 2  Changed: 1".
        let last_two = lines.len().saturating_sub(2)..lines.len();
        let Some(done) = last_two.clone().find(|at| lines[*at].starts_with(DONE)) else {
            return Answer::Changed { rows: 0 };
        };
        // What a procedure selects comes right before the count of its call.
        let selected = lines[..done].strip_suffix(&[""]).and_then(rows);
        selected.unwrap_or_else(|| {
            let count = lines[done][DONE.len()..].split(' ').next();
            Answer::Changed {
                rows: count.and_then(|count| count.parse().ok()).unwrap_or(0),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Credentials;

    fn output<'a>(code: i64, stdout: &'a str, stderr: &'a str) -> Output<'a> {
        Output {
            code,
            stdout,
            stderr,
        }
    }

    #[test]
    fn root_commands_carry_the_root_password_in_their_environment() {
        let credentials = Credentials {
            user: "crm".to_owned(),
            password: "user1".to_owned(),
            admin_password: "root1".to_owned(),
        };
        let instance = Instance {
            version: "8.4",
            credentials: &credentials,
        };
        let dump = MySql.dump(instance, "/havn-backups/3.sql");
        assert_eq!(dump.env["MYSQL_PWD"], "root1");
        assert!(!dump.command.iter().any(|part| part.contains("root1")));
        // For another version the database is made again as it is.
        let all = MySql.hand_over(instance, "/havn-backups/upgrade/all.partial");
        assert_eq!(
            all.command[all.command.len() - 3..],
            ["--add-drop-database", "--databases", "crm"]
        );
        let change = MySql.set_password(instance, "new1");
        assert!(change.command[3].contains("RETAIN CURRENT PASSWORD"));
        let restore = MySql.restore(instance, "/havn-backups/3.sql", None);
        assert_eq!(restore.env["MYSQL_PWD"], "root1");
        assert_eq!(restore.command[6..], ["crm", "/havn-backups/3.sql"]);
    }

    #[test]
    fn the_last_statement_answers() {
        // As the client of 8.4.13 and of 9.7.4 writes them.
        let select = "--------------\nselect * from orders\n--------------\n\nid\tnote\n1\t\n2\t5 rows in set\n2 rows in set\n\n";
        let update = "--------------\nupdate orders set note = 'z'\n--------------\n\nQuery OK, 12 rows affected\nRows matched: 14  Changed: 12  Warnings: 0\n\n";
        let empty =
            "--------------\nselect * from orders where id = 9\n--------------\n\nEmpty set\n\n";
        let call = "--------------\ncall two()\n--------------\n\nfirst\n1\n1 row in set\n\nsecond\n\n1 row in set\n\nQuery OK, 0 rows affected\n\n";
        let set =
            "--------------\nset names utf8mb4\n--------------\n\nQuery OK, 0 rows affected\n\n";
        let table = |table: &[&[&str]]| {
            let mut records = table.iter();
            let mut record = || {
                Some(
                    records
                        .next()?
                        .iter()
                        .map(|&cell| cell.to_owned())
                        .collect(),
                )
            };
            Answer::Rows {
                columns: record().unwrap_or_default(),
                rows: std::iter::from_fn(record).collect(),
            }
        };
        let orders = table(&[&["id", "note"], &["1", ""], &["2", "5 rows in set"]]);
        for (statements, answer) in [
            ([set, select], orders.clone()),
            ([update, select], orders),
            ([select, update], Answer::Changed { rows: 12 }),
            ([select, set], Answer::Changed { rows: 0 }),
            ([select, empty], table(&[])),
            ([update, call], table(&[&["second"], &[""]])),
        ] {
            let said = format!("{}Bye\n", statements.concat());
            assert_eq!(MySql.answer(&output(0, &said, "")), answer, "{said}");
        }
    }

    #[test]
    fn refusals_are_read_from_what_the_client_says() {
        assert_eq!(
            MySql.answer(&output(
                1,
                "",
                "ERROR 1792 (25006) at line 1: Cannot execute statement in a READ ONLY transaction.\n"
            )),
            Answer::ReadOnly {
                verb: String::new()
            }
        );
        assert_eq!(
            MySql.answer(&output(
                1,
                "",
                "ERROR 1146 (42S02) at line 1: Table 'crm.nope' doesn't exist\n"
            )),
            Answer::Error("Table 'crm.nope' doesn't exist.".to_owned())
        );
    }
}
