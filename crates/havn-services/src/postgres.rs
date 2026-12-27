//! PostgreSQL from the official image.
//!
//! The image creates the user and its database on the first start from
//! its environment. That user owns the instance: each database has a server
//! of its own, so there is nobody else to keep it from. Havn's own commands
//! run inside the container over the local socket, which the image trusts.

use std::collections::BTreeMap;

use crate::query::{Answer, parse_csv, sentence};
use crate::{Exec, Instance, Output, ServicePlugin, beside, plain, quoted};

/// PostgreSQL, one server per database.
#[derive(Clone, Copy, Debug, Default)]
pub struct Postgres;

/// How long a query or a statement Havn runs may take, in milliseconds.
const STATEMENT_TIMEOUT_MS: u32 = 60_000;

/// Where the official image of `version` has its volume, and where in it the
/// server keeps the data. Both moved in version 18, to a folder for each
/// major version. Were the volume mounted anywhere else, the data would be in
/// one without a name, which is lost when the container is made again.
fn layout(version: &str) -> (&'static str, String) {
    let major = version.split('.').next().unwrap_or_default();
    if major.parse::<u32>().is_ok_and(|major| major >= 18) {
        let volume = "/var/lib/postgresql";
        (volume, format!("{volume}/{major}/docker"))
    } else {
        let volume = "/var/lib/postgresql/data";
        (volume, volume.to_owned())
    }
}

/// Lists what is installed in every database, as the user `$1`: the name of
/// the extension, a tab, and the database.
const EXTENSIONS_USED: &str = r#"psql -qXAt -v ON_ERROR_STOP=1 -U "$1" -d postgres -c "select datname from pg_database where datallowconn" | while IFS= read -r name; do
  psql -qXAt -F $'\t' -v ON_ERROR_STOP=1 -U "$1" -d "$name" -c "select extname, current_database() from pg_extension where extname <> 'plpgsql'" || exit 1
done"#;

/// How [`RESTORE`], [`PUT_BACK`] and [`SETTLE`] begin. A dump is loaded into a
/// new database beside that of the user `$1`, and once it is whole the two
/// change names, in one transaction. The old one is called `$2` from then on,
/// a name that only this restore gives. So as long as there is one of that name
/// it can be put back, wherever the restore was cut off. In one transaction with
/// the loading none of this could be done: PostgreSQL locks each table and large
/// object until the end, and has room for some thousand locks. No database of a
/// person has a dash in its name.
///
/// Nobody may be connected while the names change, so whoever still is gets
/// disconnected.
const BESIDE: &str = r#"user=$1 old=$2 file=$3
export PGOPTIONS='-c lc_messages=C -c client_min_messages=error -c statement_timeout=0 -c lock_timeout=0 -c synchronous_commit=off'
ask() { psql -qXAt -v ON_ERROR_STOP=1 -v user="$user" -v old="$old" -U "$user" -d template1 "$@"; }
gone() { ask -c "drop database if exists \"$1\" with (force)"; }
gone_old() {
  local name names
  names=$(ask <<< "select datname from pg_database where datname like 'havn-old%' and $1") || return
  for name in $names; do gone "$name" || return; done
}
change_names() {
  local tries=0
  until why=$(ask -v new="$1" -v out="$2" -o /dev/null 2>&1 << SQL
begin;
set local synchronous_commit = on;
select pg_terminate_backend(pid) from pg_stat_activity where datname in (:'user', :'new');
alter database :"user" rename to :"out";
alter database :"new" rename to :"user";
$3
commit;
SQL
  ); do ((++tries < 5)) || return; done
}
put_back() {
  local kept
  gone havn-new && kept=$(ask <<< "select count(*) from pg_database where datname = :'old'") || return
  [ "$kept" = 0 ] || { change_names "$old" havn-new && gone havn-new; }
}
"#;

/// Puts the dump in the file `$3` in the place of the database of the user
/// `$1`. What was made since the dump, which does not know of it, is gone with
/// the database it was in.
///
/// What belongs to the server and not to what the database holds stays: its
/// users, its settings, and who may connect.
///
/// Users are in no dump. Those that own something in it, or may do something
/// with it, are made where they are missing, without a password. PostgreSQL
/// names one at a time and only when it gets there, so they are found with the
/// dump less its data: else all of that would be loaded again for each. Only
/// those of large objects are not, which count as data. Whoever owned an event
/// trigger was a superuser, and has to be one for it.
///
/// A server that has no room left for its log stops, and does not start again
/// before it has some. So the loading beside live data ends while there is a
/// little. What an earlier restore could not delete makes room first: it is in
/// the safety backup of that one.
///
/// A subscription to another database would go on in both, and keeps the one it
/// is in from being deleted.
const RESTORE: &str = r#"fail() {
  printf '%s\n' "$1" >&2
  gone havn-new 2> /dev/null
  exit 1
}
load() {
  gone havn-new && ask -c 'create database "havn-new" template template0' || exit 1
  why=$(
    pg_restore -U "$user" -d havn-new --exit-on-error --no-subscriptions "$@" "$file" 2>&1 &
    while kill -0 $! 2> /dev/null; do
      [ "$old" = havn-old ] || (($(df -Pk "$PGDATA" | awk 'NR == 2 { print $4 }') > 1048576)) || { kill $!; exit 28; }
      sleep 0.2
    done
    wait $!
  )
  case $? in
    0) ;;
    28) fail 'less than 1 GiB of disk was left while the backup was loaded beside what is there' ;;
    *) false ;;
  esac
}
let_in() {
  local role=$(sed -n 's/^.*ERROR:  role "\(.*\)" does not exist$/\1/p' <<< "$why")
  if [ -n "$role" ]; then
    ask -v role="$role" <<< 'create role :"role"'
  elif [[ $why = *'permission denied to change owner of event trigger'* ]]; then
    pg_restore --schema-only -f - "$file" | sed -n 's/^ALTER EVENT TRIGGER .* OWNER TO \(.*\);$/alter role \1 superuser;/p' | grep . | ask
  else
    false
  fi
}
put_back || fail "$why"
gone_old "datname <> :'old'" || exit 1
[ -z "$(ask <<< "select 1 from pg_subscription join pg_database d on d.oid = subdbid where datname = :'user'")" ] ||
  fail 'the database subscribes to another one, which cannot be taken back. Drop its subscriptions first'
until load --schema-only; do let_in || fail "$why"; done
until load; do let_in || fail "$why"; done
own=$(pg_dump -U "$user" -d "$user" --create --schema-only --exclude-schema='*' |
  awk '/^(ALTER|GRANT|REVOKE) .*DATABASE / { on = 1 } on; /;$/ { on = 0 }') || fail 'its settings cannot be read'
change_names havn-new "$old" "select format('comment on database %I is %L', :'user', shobj_description(oid, 'pg_database')) from pg_database where datname = :'old' \gexec
$own" || fail "$why"
[ "$old" != havn-old ] || gone_old true
true"#;

/// Undoes a [`RESTORE`], however far it got, if its old database is there
/// still.
const PUT_BACK: &str = r#"put_back || { printf '%s\n' "$why" >&2; exit 1; }"#;

/// Deletes the databases whose place a dump took.
const SETTLE: &str = "gone_old true";

/// Writes every database to the file `$2`, as the user `$1`, and to `$3` the
/// settings of the server that were changed with ALTER SYSTEM: those are in
/// no dump.
const HAND_OVER: &str =
    r#"pg_dumpall -U "$1" --file="$2" && cp "$PGDATA/postgresql.auto.conf" "$3""#;

/// Loads the file `$2` into a new server as its user `$1`. The image has made
/// that user and its database already, and the file makes both, so the
/// database goes first and the first line that makes the user is left out.
/// The planner knows nothing of the new tables until they are analyzed.
///
/// Then come the settings in `$3`, for when the server starts again.
/// Each is tried first, and those this version does not know, or whose value
/// it does not take, are printed instead: it would not start with them.
const TAKE_OVER: &str = r#"if [ "$1" != postgres ]; then
  psql -qX -v ON_ERROR_STOP=1 -U "$1" -d postgres -c "drop database \"$1\" with (force)" || exit 1
fi
LC_ALL=C sed "0,/^CREATE ROLE \"\?$1\"\?;\$/{//d;}" "$2" | psql -qX -v ON_ERROR_STOP=1 -U "$1" -d postgres -o /dev/null || exit 1
vacuumdb -q -U "$1" --all --analyze-only 2> /dev/null || true
sed -nE "/^[A-Za-z_][A-Za-z0-9_.]* = '.*'\$/p" "$3" | while IFS= read -r line; do
  name=${line%% *}
  value=${line#*\'} value=${value%\'} value=${value//\'\'/\'} value=${value//\\\\/\\}
  if postgres -C "$name" -c "$name=$value" > /dev/null 2>&1; then
    printf '%s\n' "$line" >> "$PGDATA/postgresql.auto.conf" || exit 1
  else
    printf '%s\n' "$name"
  fi
done"#;

/// Builds the indexes again, as the user `$1`, of each database whose text the
/// operating system of this image sorts in another way than the one before
/// it. PostgreSQL would miss rows it looks up in them. Those on numbers,
/// times and the like stay. An index that cannot be built holds up no other;
/// it is printed after the name of its database, with the reason.
///
/// A database is marked before its first index is built. If that is cut off,
/// some of its indexes suit this image and some the one before, and either of
/// them has to begin again.
const REFIT: &str = r#"ask() { psql -qXAt -v ON_ERROR_STOP=1 -U "$user" -d postgres "$@"; }
user=$1
indexes="select format('reindex index %I.%I', n.nspname, c.relname)
  from pg_index i join pg_class c on c.oid = i.indexrelid join pg_namespace n on n.oid = c.relnamespace
  where c.relkind = 'i' and c.relpersistence <> 't' and n.nspname not in ('pg_catalog', 'pg_toast', 'information_schema')
  and (i.indexprs is not null or i.indpred is not null or exists (select from pg_attribute a
    where a.attrelid = c.oid and a.atttypid <> all ('{bool,int2,int4,int8,oid,uuid,date,timestamp,timestamptz}'::regtype[])))
  \gexec"
ask -c "select datname from pg_database where datallowconn and datcollversion is distinct from pg_database_collation_actual_version(oid)" | while IFS= read -r name; do
  ask -v name="$name" <<< "update pg_database set datcollversion = 'unfinished' where datname = :'name'" || exit 1
  said=$(psql -qXAt -U "$user" -d "$name" 2>&1 <<< "$indexes") && ended=well || ended=badly
  why=$(sed -n 's/^.*\(ERROR\|FATAL\): *//p' <<< "$said")
  if [ "$ended" = well ] && [ -z "$why" ]; then
    ask -v name="$name" <<< 'alter database :"name" refresh collation version' || exit 1
  else
    while IFS= read -r line; do printf '%s: %s\n' "$name" "$line"; done <<< "${why:-$said}"
  fi
done"#;

/// `script`, which fails if any part of it does, with the user as its `$1`
/// and then `more`.
fn bash(instance: Instance<'_>, script: &str, more: &[&str]) -> Exec {
    let fixed = ["bash", "-o", "pipefail", "-c", script, "bash"];
    let user = instance.credentials.user.as_str();
    Exec::new(fixed.iter().chain([&user]).chain(more).copied())
}

/// The same for a `script` about a database beside that of the user, which is
/// or will be called `old`.
fn with_old(instance: Instance<'_>, script: &str, old: &str, more: &[&str]) -> Exec {
    let more: Vec<&str> = [old].iter().chain(more).copied().collect();
    bash(instance, &format!("{BESIDE}{script}"), &more)
}

/// What the old database is called after a restore `over` live data. One that
/// is over nothing keeps none.
fn old_name(over: Option<u32>) -> String {
    over.map_or_else(|| "havn-old".to_owned(), |over| format!("havn-old-{over}"))
}

/// Where the settings go that are handed over with `file`.
fn settings(file: &str) -> String {
    beside(file, "settings")
}

fn psql(instance: Instance<'_>) -> Vec<String> {
    let user = &instance.credentials.user;
    [
        "psql",
        "-X",
        "-v",
        "ON_ERROR_STOP=1",
        "-U",
        user,
        "-d",
        user,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Makes the user that reading queries sign in as, the first time. Taking on
/// a role would not do: who signed in as the superuser can lay it down again
/// within one query. No database's own user has a dash in its name.
///
/// A name in a query means the same table as for the database's own user, who
/// runs this: that one may have a search path or a schema of its own.
///
/// Two queries at a time may both get here. What fails for one of them, the
/// other has done.
const MAKE_READER: &str = r#"do $$ declare
  path text := (select coalesce(string_agg(quote_ident(name), ', ' order by place), 'pg_catalog')
    from unnest(current_schemas(false)) with ordinality as schemas (name, place));
begin
  if not exists (select from pg_roles where rolname = 'havn-reader') then
    create role "havn-reader" login in role pg_read_all_data;
    execute format('grant connect on database %I to "havn-reader"', current_database());
  end if;
  if not exists (select from pg_roles where rolname = 'havn-reader' and 'search_path=' || path = any (rolconfig)) then
    execute 'alter role "havn-reader" set search_path to ' || path;
  end if;
exception when others then null;
end $$"#;

fn psql_with(instance: Instance<'_>, flags: &[&str], sql: &str) -> Exec {
    let mut command = psql(instance);
    command.extend(flags.iter().map(|flag| (*flag).to_owned()));
    command.extend(["-c".to_owned(), sql.to_owned()]);
    Exec {
        command,
        env: BTreeMap::new(),
    }
}

impl ServicePlugin for Postgres {
    fn kind(&self) -> &'static str {
        "postgres"
    }

    fn image(&self, version: &str) -> String {
        format!("postgres:{version}")
    }

    fn data_dir(&self, version: &str) -> &'static str {
        layout(version).0
    }

    fn env(&self, instance: Instance<'_>) -> BTreeMap<String, String> {
        let credentials = instance.credentials;
        BTreeMap::from([
            ("POSTGRES_USER".to_owned(), credentials.user.clone()),
            ("POSTGRES_PASSWORD".to_owned(), credentials.password.clone()),
            ("POSTGRES_DB".to_owned(), credentials.user.clone()),
            ("PGDATA".to_owned(), layout(instance.version).1),
        ])
    }

    fn ready(&self, instance: Instance<'_>) -> Exec {
        // Over TCP: the server of the image's first-start setup listens on
        // the socket only, so this passes once the real one is up.
        let user = &instance.credentials.user;
        Exec::new([
            "pg_isready",
            "-q",
            "-h",
            "127.0.0.1",
            "-U",
            user,
            "-d",
            user,
        ])
    }

    fn prepare(&self, instance: Instance<'_>) -> Exec {
        psql_with(instance, &[], "select 1")
    }

    fn set_password(&self, instance: Instance<'_>, new: &str) -> Exec {
        let user = quoted(&instance.credentials.user);
        psql_with(
            instance,
            &[],
            &format!("ALTER ROLE {user} PASSWORD '{}'", plain(new)),
        )
    }

    fn extensions(&self, instance: Instance<'_>) -> Option<Exec> {
        Some(psql_with(
            instance,
            &["-A", "-t"],
            "select extname || ' ' || extversion from pg_extension where extname <> 'plpgsql' order by 1",
        ))
    }

    fn extensions_used(&self, instance: Instance<'_>) -> Option<Exec> {
        Some(bash(instance, EXTENSIONS_USED, &[]))
    }

    fn extensions_there(&self, instance: Instance<'_>) -> Option<Exec> {
        Some(psql_with(
            instance,
            &["-A", "-t"],
            "select name from pg_available_extensions",
        ))
    }

    fn dump(&self, instance: Instance<'_>, file: &str) -> Exec {
        let user = &instance.credentials.user;
        Exec::new([
            "pg_dump",
            "-U",
            user,
            "-d",
            user,
            "--format=custom",
            &format!("--file={file}"),
        ])
    }

    fn restore(&self, instance: Instance<'_>, file: &str, over: Option<u32>) -> Exec {
        with_old(instance, RESTORE, &old_name(over), &[file])
    }

    fn put_back(&self, instance: Instance<'_>, over: u32) -> Option<Exec> {
        Some(with_old(instance, PUT_BACK, &old_name(Some(over)), &[]))
    }

    fn settle(&self, instance: Instance<'_>) -> Option<Exec> {
        Some(with_old(instance, SETTLE, "", &[]))
    }

    fn count(&self, instance: Instance<'_>) -> Exec {
        psql_with(
            instance,
            &["-A", "-t"],
            "select count(*) from information_schema.tables where table_schema not in ('pg_catalog', 'information_schema')",
        )
    }

    /// An extension may have more tables in one version than in another.
    fn count_lasting(&self, instance: Instance<'_>) -> Exec {
        psql_with(
            instance,
            &["-A", "-t"],
            "select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p') and c.relpersistence <> 't' and n.nspname not in ('pg_catalog', 'information_schema') and not exists (select from pg_depend d where d.classid = 'pg_class'::regclass and d.objid = c.oid and d.deptype = 'e')",
        )
    }

    /// Every database, every user with its password, who may do what, and the
    /// settings of the server.
    fn hand_over(&self, instance: Instance<'_>, file: &str) -> Exec {
        bash(instance, HAND_OVER, &[file, &settings(file)])
    }

    fn handed_over(&self, file: &str) -> Vec<String> {
        vec![file.to_owned(), settings(file)]
    }

    fn take_over(&self, instance: Instance<'_>, file: &str) -> Exec {
        bash(instance, TAKE_OVER, &[file, &settings(file)])
    }

    fn refit(&self, instance: Instance<'_>) -> Option<Exec> {
        Some(bash(instance, REFIT, &[]))
    }

    fn query(&self, instance: Instance<'_>, sql: &str, write: bool) -> Option<Exec> {
        let mut options = format!("-c statement_timeout={STATEMENT_TIMEOUT_MS}");
        // Of several statements the last one answers, and then it is asked
        // how many rows that was about.
        let mut flags = vec!["-q", "--csv", "-v", "SHOW_ALL_RESULTS=off"];
        if !write {
            // The transaction refuses to change a table. The user may read
            // them all and is no superuser, which keeps functions from
            // reaching further: other connections, files, replication. A
            // table with row-level security is then an error rather than
            // an answer with rows missing.
            options.push_str(" -c default_transaction_read_only=on -c row_security=off");
            // The options count for the superuser too, who makes that user.
            flags.extend(["-c", "set default_transaction_read_only = off"]);
            flags.extend(["-c", MAKE_READER, "-c", r"\connect - havn-reader"]);
        }
        let mut query = psql_with(instance, &flags, sql).env("PGOPTIONS", &options);
        query
            .command
            .extend(["-c", r"\echo :ROW_COUNT"].map(str::to_owned));
        Some(query)
    }

    fn answer(&self, output: &Output<'_>) -> Answer {
        if !output.ok() {
            let line = output
                .stderr
                .lines()
                .find_map(|line| line.split_once("ERROR:").map(|(_, rest)| rest.trim()))
                .unwrap_or_else(|| output.stderr.lines().next().unwrap_or_default().trim());
            if let Some(verb) = line
                .strip_prefix("cannot execute ")
                .and_then(|rest| rest.strip_suffix(" in a read-only transaction"))
            {
                return Answer::ReadOnly {
                    verb: verb.to_owned(),
                };
            }
            return Answer::Error(sentence(line));
        }
        let text = output.stdout.trim_end_matches('\n');
        let Some((table, _)) = text.rsplit_once('\n') else {
            return Answer::Changed {
                rows: text.parse().unwrap_or(0),
            };
        };
        let mut records = parse_csv(table).into_iter();
        let columns = records.next().unwrap_or_default();
        Answer::Rows {
            columns,
            rows: records.collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Credentials;

    fn credentials() -> Credentials {
        Credentials {
            user: "shop".to_owned(),
            password: "abc123".to_owned(),
            admin_password: String::new(),
        }
    }

    fn instance(credentials: &Credentials) -> Instance<'_> {
        Instance {
            version: "17.2",
            credentials,
        }
    }

    fn output<'a>(code: i64, stdout: &'a str, stderr: &'a str) -> Output<'a> {
        Output {
            code,
            stdout,
            stderr,
        }
    }

    #[test]
    fn the_image_makes_the_user_and_its_database() {
        let credentials = credentials();
        let env = Postgres.env(instance(&credentials));
        assert_eq!(env["POSTGRES_USER"], "shop");
        assert_eq!(env["POSTGRES_DB"], "shop");
        assert_eq!(env["POSTGRES_PASSWORD"], "abc123");
        assert_eq!(Postgres.image("17.2"), "postgres:17.2");
    }

    #[test]
    fn the_data_is_on_the_volume_whatever_the_version() {
        let credentials = credentials();
        for (version, volume, data) in [
            (
                "15.10",
                "/var/lib/postgresql/data",
                "/var/lib/postgresql/data",
            ),
            (
                "17.12",
                "/var/lib/postgresql/data",
                "/var/lib/postgresql/data",
            ),
            (
                "18.7",
                "/var/lib/postgresql",
                "/var/lib/postgresql/18/docker",
            ),
            (
                "19.0",
                "/var/lib/postgresql",
                "/var/lib/postgresql/19/docker",
            ),
        ] {
            let instance = Instance {
                version,
                credentials: &credentials,
            };
            assert_eq!(Postgres.data_dir(version), volume);
            assert_eq!(Postgres.env(instance)["PGDATA"], data);
            assert!(data.starts_with(volume), "{version}");
        }
    }

    #[test]
    fn a_new_server_takes_everything_over_as_the_same_user() {
        let credentials = credentials();
        let file = "/havn-backups/upgrade/all.partial";
        let out = Postgres.hand_over(instance(&credentials), file).command;
        assert!(out[4].starts_with("pg_dumpall "));
        // Its settings are in a file of their own, with an ending that keeps
        // it out of Havn's own backup too.
        let settings = "/havn-backups/upgrade/settings.partial";
        assert_eq!(Postgres.handed_over(file), [file, settings]);
        assert_eq!(out[5..], ["bash", "shop", file, settings]);
        let taken = Postgres.take_over(instance(&credentials), file).command;
        assert_eq!(taken[..4], ["bash", "-o", "pipefail", "-c"]);
        assert_eq!(taken[5..], ["bash", "shop", file, settings]);
        // Text in a table that looks like the line that makes the user stays:
        // only the first such line goes.
        assert!(taken[4].contains(r#"sed "0,/^CREATE ROLE \"\?$1\"\?;\$/{//d;}""#));
    }

    #[test]
    fn a_reading_query_is_kept_from_writing_by_the_database() {
        let credentials = credentials();
        let reading = Postgres
            .query(instance(&credentials), "delete from orders", false)
            .unwrap();
        for option in ["default_transaction_read_only=on", "row_security=off"] {
            assert!(reading.env["PGOPTIONS"].contains(option), "{option}");
        }
        let asked = &reading.command[reading.command.len() - 6..];
        assert_eq!(asked[..2], ["-c", r"\connect - havn-reader"]);
        assert_eq!(asked[2..4], ["-c", "delete from orders"]);
        let writing = Postgres
            .query(instance(&credentials), "delete from orders", true)
            .unwrap();
        assert!(!writing.command.iter().any(|part| part.contains("reader")));
        assert_eq!(writing.env["PGOPTIONS"], "-c statement_timeout=60000");
        let asked = &writing.command[writing.command.len() - 4..];
        assert_eq!(
            asked,
            ["-c", "delete from orders", "-c", r"\echo :ROW_COUNT"]
        );
    }

    #[test]
    fn answers_are_read_from_psql() {
        assert_eq!(
            Postgres.answer(&output(0, "id,name\n1,a\n2,\"b, c\"\n2\n", "")),
            Answer::Rows {
                columns: vec!["id".to_owned(), "name".to_owned()],
                rows: vec![
                    vec!["1".to_owned(), "a".to_owned()],
                    vec!["2".to_owned(), "b, c".to_owned()]
                ],
            }
        );
        assert_eq!(
            Postgres.answer(&output(0, "48210\n", "")),
            Answer::Changed { rows: 48210 }
        );
        // A table without rows is one still.
        assert_eq!(
            Postgres.answer(&output(0, "count\n0\n", "")),
            Answer::Rows {
                columns: vec!["count".to_owned()],
                rows: Vec::new(),
            }
        );
        assert_eq!(
            Postgres.answer(&output(
                1,
                "",
                "ERROR:  cannot execute DELETE in a read-only transaction\n"
            )),
            Answer::ReadOnly {
                verb: "DELETE".to_owned()
            }
        );
        assert_eq!(
            Postgres.answer(&output(
                1,
                "",
                "ERROR:  relation \"nope\" does not exist\nLINE 1: select * from nope\n"
            )),
            Answer::Error("Relation \"nope\" does not exist.".to_owned())
        );
    }
}
