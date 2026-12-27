//! What a command "prints" in a container of the mock runtime when no test
//! has said otherwise.
//!
//! No program runs here. A few shell builtins answer the way a shell
//! would, so a person trying the console sees something sensible; every
//! other command succeeds and prints nothing, so what Havn runs inside its
//! own containers (a database's readiness check, a backup) works on
//! `havn server --runtime mock`. A scan of an image finds nothing: there is
//! nothing in the images here.

use std::collections::BTreeMap;

use crate::ExecReply;

/// What the scanner Havn runs says of an image in which it finds nothing.
const NOTHING_FOUND: &str = r#"{
    "SchemaVersion": 2,
    "Metadata": {"OS": {"Family": "alpine", "Name": "3.20.1"}},
    "Results": [{"Target": "alpine 3.20.1", "Class": "os-pkgs"}]
}"#;

/// The file that `command` puts its input into, if that is all it does:
/// `cat > /tmp/dump`.
pub(crate) fn taking_in(command: &[String]) -> Option<String> {
    let file = script(command).strip_prefix("cat > ")?.trim().to_owned();
    (!file.contains(char::is_whitespace)).then_some(file)
}

/// What running `command` prints, and its exit code, in a container where
/// commands wrote `files`.
pub(crate) fn run(command: &[String], files: &BTreeMap<String, Vec<u8>>) -> ExecReply {
    if command.iter().any(|word| word == "trivy") {
        return ExecReply {
            stdout: NOTHING_FOUND.into(),
            ..ExecReply::default()
        };
    }
    let line = script(command);
    let mut words = line.split_whitespace();
    let program = words.next().unwrap_or_default();
    let rest: Vec<&str> = words.collect();
    match program {
        "false" => ExecReply {
            code: 1,
            ..ExecReply::default()
        },
        "echo" => ExecReply {
            stdout: format!("{}\n", rest.join(" ")).into_bytes(),
            ..ExecReply::default()
        },
        // `stat -c %s FILE`: how large a file is.
        "stat" => match rest.last().and_then(|file| files.get(*file)) {
            Some(file) => ExecReply {
                stdout: format!("{}\n", file.len()).into_bytes(),
                ..ExecReply::default()
            },
            None => ExecReply {
                code: 1,
                ..ExecReply::default()
            },
        },
        // No file is there, so none has anything in it.
        "wc" => ExecReply {
            stdout: b"0\n".to_vec(),
            ..ExecReply::default()
        },
        "exit" => ExecReply {
            code: rest.first().and_then(|code| code.parse().ok()).unwrap_or(0),
            ..ExecReply::default()
        },
        _ => ExecReply::default(),
    }
}

/// The script a shell was asked to run (`sh -c '…'`, `cmd /S /C …`), or
/// the words themselves.
fn script(command: &[String]) -> String {
    let flag = command
        .iter()
        .position(|word| word == "-c" || word.eq_ignore_ascii_case("/c"));
    match flag {
        Some(index) => command[index + 1..].join(" "),
        None => command.join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn echo_prints_its_words_through_a_shell() {
        let line = ["sh", "-c", "echo hello there"].map(str::to_owned);
        let reply = run(&line, &BTreeMap::new());
        assert_eq!(reply.stdout, b"hello there\n");
        assert_eq!(reply.code, 0);
    }

    #[test]
    fn exit_codes_are_kept_and_other_programs_succeed_silently() {
        let run = |line| run(&words(line), &BTreeMap::new());
        assert_eq!(run("exit 3").code, 3);
        assert_eq!(run("false").code, 1);
        assert_eq!(run("pg_isready -q"), ExecReply::default());
    }

    #[test]
    fn a_command_that_only_writes_its_input_to_a_file_is_known() {
        let line = ["/bin/sh", "-c", "cat > /tmp/dump"].map(str::to_owned);
        assert_eq!(taking_in(&line).as_deref(), Some("/tmp/dump"));
        assert_eq!(taking_in(&words("cat /tmp/dump")), None);
        assert_eq!(taking_in(&words("cat > /tmp/dump && true")), None);
    }
}
